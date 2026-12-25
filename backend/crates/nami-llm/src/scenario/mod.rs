//! End-to-end scenario orchestrator, iterative shock adjustments, and LLM-free
//! portfolio analytics surfaces.
//!
//! Orchestrates: cache check -> optional pre-LLM MTM marking -> market fetch
//! (overlapping benchmark & engine preparation) -> analog selection -> empirical
//! envelope -> grounded / analog-only narrative & shock extraction -> betas &
//! analog replay -> Conditional Shapley attribution -> diagnostics -> canonical
//! cache write -> post-cache MTM & benchmark overlays.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};

#[cfg(test)]
use chrono::Duration;
use chrono::{NaiveDate, Utc};
use futures_util::future::join_all;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};

use nami_core::calendar::{latest_market_date, resolve_effective_market_date};
use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::events::{
    events_version, filter_events_as_of, load_events, summarize_events, EventSummary,
    HistoricalEvent,
};
use nami_core::hashing::{
    default_regression_spec, horizon_scenario_cache_key, scenario_cache_key, HorizonCacheKeyInput,
    ScenarioCacheKeyInput,
};
use nami_core::matrix::{BetaMatrix, EventReturnsMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::{
    sample_benchmark, sample_portfolios, Portfolio, CASH_TICKER, MAX_PORTFOLIO_POSITIONS,
};
use nami_core::samples::{
    sample_scenario_by_key, scenario_fallback_recipe, FallbackBlend, SAMPLE_SCENARIOS,
};
use nami_core::schemas::{
    AnalogEventReturns, AnalogReplay, AnalogReplayEntry, AnalogSelection, BookProfileNameFit,
    BookProfileResponse, EventsReplayResponse, EventsReplayRow, FactorShock,
    HorizonCheckpointInput, HorizonPathResponse, HorizonWeightMode, MarkResult, NarrativeMode,
    OptimizationBookMode, OptimizationGoal, OptimizerBound, OptimizerView, PnLUncertainty,
    PortfolioOptimizeResponse, RegressionQuality, RollingEnvelopeRow, ScenarioResult,
    ShockAdjustment, ShockAdjustmentKind, ShockCompletionResponse, ShockEditScope,
    StressPackResponse, SupportedLanguage, TickerRegressionQuality,
};
use nami_core::traits::{JsonCache, MarketDataProvider, ProgressSink};
use nami_core::universe::{
    factor_by_name, factor_prompt_descriptions, factor_unit_for_column, factor_universe_version,
    FactorPromptDescription, FactorReturnUnit, FACTORS,
};
use nami_core::wealth::{
    PortfolioValuationResponse, ReverseStressResponse, RiskAnalyticsResponse, RunManifest,
};
use nami_core::{HORIZON_PROMPT_VERSION, MIN_REGRESSION_WEEKS, REGRESSION_ESTIMATOR_ID};
use nami_data::{
    convert_weekly_returns_to_usd, fetch_regime_indicators, mark_book, SourcedFactorReturns,
    WarmCache,
};
use nami_math::{
    analog_replay_pnl_in_basis, build_market_regime_context, build_universe_fitting_portfolio,
    complete_and_score_shocks, compute_envelope_from_matrix, compute_horizon_path,
    compute_reverse_stress, compute_risk_analytics, compute_rolling_horizon_envelope,
    compute_severity_ladder_coherent, envelope_from_map, envelope_to_map,
    estimate_betas_stats_and_residuals_tiered, fit_equity_relative_basis,
    generate_risk_diagnostics_with_cov, localize_diagnostics_ja, merge_jgb_macro_context,
    optimize_portfolio_math_extended, portfolio_idio_band_empirical, portfolio_pnl,
    portfolio_pnl_direct_relative, scenario_fallback_shocks, scenario_inputs_from_stress_pack,
    score_stress_pack_in_basis, select_vintage_factors, shrunk_covariance,
    validate_factor_overrides, validate_horizon_proposal, validate_shock_proposal,
    warm_full_conditional_explainer, ExecutablePlanInput, GroupWeightBound,
    HorizonPathComputeInput, OptimizePortfolioInput, OptimizerScenarioInput, RelativeBasis,
    RiskAnalyticsInput, StressScenarioSpec, DEFAULT_MIN_BACKGROUND_ROWS,
};

use crate::gemini_client::{GeminiService, ProposeHorizonShocksRequest, ProposeShocksRequest};
use crate::prompts::PROMPT_VERSION;

/// Minimum eligible historical analog events required for envelope construction.
pub const MIN_ELIGIBLE_ANALOG_EVENTS: usize = 2;

/// Minimum unique historical analogs accepted from LLM selection or pinned runs.
pub const MIN_SELECTED_ANALOGS: usize = 2;

/// Maximum unique historical analogs accepted from LLM selection or pinned runs.
pub const MAX_SELECTED_ANALOGS: usize = 5;

/// Upper bound on distinct keys tracked concurrently by [`ScenarioSingleFlight`].
pub const MAX_INFLIGHT_KEYS: usize = 64;

const REGIME_LOOKBACK_WEEKS: usize = 52;
const STRESS_PACK_MAX_CONCURRENT_LOOKUPS: usize = 6;
const STRESS_PACK_SUMMARY_MAX_CHARS: usize = 240;

/// Dependency bundle for scenario orchestration, adjustments, and analytics.
#[derive(Clone)]
pub struct ScenarioEngineDeps {
    pub config: Config,
    pub market: Arc<dyn MarketDataProvider>,
    pub warm_cache: Arc<WarmCache>,
    pub scenario_cache: Arc<dyn JsonCache>,
    pub decomposition_cache: Arc<dyn JsonCache>,
    pub single_flight: Arc<ScenarioSingleFlight>,
}

// ---------------------------------------------------------------------------
// Refcounted key-scoped async single-flight lock
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct SingleFlightSlot {
    lock: Arc<AsyncMutex<()>>,
    refcount: usize,
}

#[derive(Debug)]
struct SlotRefGuard {
    inflight: Arc<StdMutex<HashMap<String, SingleFlightSlot>>>,
    key: String,
    lock: Arc<AsyncMutex<()>>,
}

impl Drop for SlotRefGuard {
    fn drop(&mut self) {
        let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        let should_remove = if let Some(slot) = map.get_mut(&self.key) {
            if Arc::ptr_eq(&slot.lock, &self.lock) {
                slot.refcount = slot.refcount.saturating_sub(1);
                slot.refcount == 0
            } else {
                false
            }
        } else {
            false
        };
        if should_remove {
            map.remove(&self.key);
        }
    }
}

/// Guard returned by [`ScenarioSingleFlight::acquire`].
///
/// Field declaration order is load-bearing: `_permit` drops FIRST to release the
/// async mutex, and `_ref_guard` drops SECOND to decrement the refcount and
/// delete the map entry only when `refcount == 0` and `Arc::ptr_eq` matches.
#[derive(Debug)]
pub struct SingleFlightGuard {
    held: bool,
    _permit: Option<OwnedMutexGuard<()>>,
    _ref_guard: Option<SlotRefGuard>,
}

impl SingleFlightGuard {
    /// `true` when this caller holds the serialized per-key lock; `false` when
    /// the inflight key map reached capacity and degraded to unserialized execution.
    pub fn is_held(&self) -> bool {
        self.held
    }
}

/// Key-scoped async single-flight coordinator preventing concurrent duplicate
/// paid pipelines for the same scenario cache key.
///
/// Cancellation-safe: if a waiter is dropped while awaiting the per-key mutex,
/// its [`SlotRefGuard`] still decrements the refcount and prunes the slot.
type BookModelCacheEntry = (std::time::Instant, FittedBookModel, String);
type BookModelCacheMap = Arc<StdMutex<IndexMap<String, BookModelCacheEntry>>>;

#[derive(Debug)]
pub struct ScenarioSingleFlight {
    inflight: Arc<StdMutex<HashMap<String, SingleFlightSlot>>>,
    max_keys: usize,
    book_model_cache: BookModelCacheMap,
}

impl Default for ScenarioSingleFlight {
    fn default() -> Self {
        Self::new()
    }
}

impl ScenarioSingleFlight {
    pub fn new() -> Self {
        Self::with_max_keys(MAX_INFLIGHT_KEYS)
    }

    pub fn with_max_keys(max_keys: usize) -> Self {
        Self {
            inflight: Arc::new(StdMutex::new(HashMap::new())),
            max_keys,
            book_model_cache: Arc::new(StdMutex::new(IndexMap::new())),
        }
    }

    pub(crate) fn get_cached_book_model(&self, key: &str) -> Option<(FittedBookModel, String)> {
        let mut guard = self
            .book_model_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, model, as_of)) = guard.get(key) {
            if at.elapsed() < std::time::Duration::from_secs(600) {
                return Some((model.clone(), as_of.clone()));
            }
            guard.shift_remove(key);
        }
        None
    }

    pub(crate) fn put_cached_book_model(&self, key: String, model: FittedBookModel, as_of: String) {
        let mut guard = self
            .book_model_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while guard.len() >= 32 {
            guard.shift_remove_index(0);
        }
        guard.insert(key, (std::time::Instant::now(), model, as_of));
    }

    pub fn inflight_count(&self) -> usize {
        self.inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub async fn acquire(&self, key: &str) -> SingleFlightGuard {
        let (lock, ref_guard) = {
            let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            let lock = if let Some(slot) = map.get_mut(key) {
                slot.refcount += 1;
                Arc::clone(&slot.lock)
            } else {
                if map.len() >= self.max_keys {
                    return SingleFlightGuard {
                        held: false,
                        _permit: None,
                        _ref_guard: None,
                    };
                }
                let lock = Arc::new(AsyncMutex::new(()));
                map.insert(
                    key.to_string(),
                    SingleFlightSlot {
                        lock: Arc::clone(&lock),
                        refcount: 1,
                    },
                );
                lock
            };
            let ref_guard = SlotRefGuard {
                inflight: Arc::clone(&self.inflight),
                key: key.to_string(),
                lock: Arc::clone(&lock),
            };
            (lock, ref_guard)
        };

        let permit = lock.lock_owned().await;
        SingleFlightGuard {
            held: true,
            _permit: Some(permit),
            _ref_guard: Some(ref_guard),
        }
    }
}

// ---------------------------------------------------------------------------
// Request types & cache key helpers
// ---------------------------------------------------------------------------

/// Input parameters for [`run_scenario`].
#[derive(Debug, Clone)]
pub struct RunScenarioRequest {
    pub scenario_text: String,
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub market_date: Option<NaiveDate>,
    pub position_quantities: Option<IndexMap<String, f64>>,
    pub portfolio_nav: Option<f64>,
    pub reporting_currency: Option<String>,
    pub benchmark: Option<String>,
    pub pinned_event_ids: Option<Vec<String>>,
    pub language: SupportedLanguage,
    pub skip_cache: bool,
}

/// Input parameters for [`adjust_scenario_shocks`].
#[derive(Debug, Clone)]
pub struct AdjustScenarioRequest {
    pub cache_key: String,
    pub overrides: Option<IndexMap<String, f64>>,
    pub adjustment_text: Option<String>,
    pub benchmark: Option<String>,
}

fn non_empty_map(map: Option<&IndexMap<String, f64>>) -> Option<&IndexMap<String, f64>> {
    map.filter(|m| !m.is_empty())
}

#[allow(clippy::too_many_arguments)]
fn compute_scenario_cache_key_for_effective_date(
    scenario_text: &str,
    portfolio_key: &str,
    portfolio_holdings: &IndexMap<String, f64>,
    config: &Config,
    effective_as_of: NaiveDate,
    position_quantities: Option<&IndexMap<String, f64>>,
    pinned_event_ids: Option<&[String]>,
    language: SupportedLanguage,
) -> Result<String> {
    let active_qty = non_empty_map(position_quantities);
    let holdings_bt: BTreeMap<String, f64> = if active_qty.is_some() {
        BTreeMap::new()
    } else {
        portfolio_holdings
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    };
    let qty_bt: Option<BTreeMap<String, f64>> = active_qty.map(|qtys| {
        qtys.iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect::<BTreeMap<_, _>>()
    });
    let rspec = default_regression_spec(config.beta_lookback_weeks, config.ridge_alpha);
    let ev_ver = events_version()?;
    Ok(scenario_cache_key(&ScenarioCacheKeyInput {
        scenario_text,
        portfolio_key,
        portfolio_holdings: &holdings_bt,
        market_date: effective_as_of,
        model_id: &config.vertex_model_id,
        prompt_version: PROMPT_VERSION,
        factor_universe_version: factor_universe_version(),
        events_version: ev_ver,
        regression_spec: &rspec,
        position_quantities: qty_bt.as_ref(),
        pinned_event_ids,
        structured_thinking_level: config.structured_thinking_level.as_deref(),
        selection_thinking_level: config.selection_thinking_level.as_deref(),
        language: language.as_str(),
    }))
}

/// Compute the deterministic scenario cache key identically to [`run_scenario`].
///
/// Resolves `effective_as_of` relative to `latest_market_date()`, clears holdings
/// to `{}` when `position_quantities` is present, and folds `regression_spec`,
/// `factor_universe_version`, `events_version`, optional thinking levels, optional
/// `pinned_event_ids`, and `language` (when `!= "en"`).
#[allow(clippy::too_many_arguments)]
pub fn compute_scenario_cache_key(
    scenario_text: &str,
    portfolio_key: &str,
    portfolio_holdings: &IndexMap<String, f64>,
    config: &Config,
    market_date: Option<NaiveDate>,
    position_quantities: Option<&IndexMap<String, f64>>,
    pinned_event_ids: Option<&[String]>,
    language: SupportedLanguage,
) -> Result<String> {
    let live_as_of = latest_market_date();
    let requested_as_of = market_date.unwrap_or(live_as_of);
    let effective_as_of = resolve_effective_market_date(requested_as_of, live_as_of);
    compute_scenario_cache_key_for_effective_date(
        scenario_text,
        portfolio_key,
        portfolio_holdings,
        config,
        effective_as_of,
        position_quantities,
        pinned_event_ids,
        language,
    )
}

/// Guard wrapping a background `tokio::task::JoinHandle` that aborts the task if dropped
/// before being explicitly awaited (e.g., on early `?` error or client disconnect cancellation).
struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T: Send + 'static> AbortOnDrop<Result<T>> {
    /// Stop before the next paid model call when the background task has already failed.
    async fn stop_if_failed(self, what: &str) -> Result<Self> {
        if !self.0.as_ref().is_some_and(|h| h.is_finished()) {
            return Ok(self);
        }
        let value = self
            .join()
            .await
            .map_err(|e| NamiError::Internal(format!("{what} task join failed: {e}")))??;
        Ok(Self(Some(tokio::spawn(std::future::ready(Ok(value))))))
    }
}

impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    async fn join(mut self) -> std::result::Result<T, tokio::task::JoinError> {
        let handle = self
            .0
            .take()
            .expect("AbortOnDrop handle taken at most once");
        handle.await
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

fn checked_next_day(date: NaiveDate) -> Result<NaiveDate> {
    date.checked_add_days(chrono::Days::new(1))
        .ok_or_else(|| NamiError::Validation(format!("Market date '{date}' is out of range.")))
}

/// Resolve the display benchmark ticker: explicit request wins, else portfolio's
/// benchmark, else the sample portfolio's configured benchmark. Invalid symbols are ignored.
pub fn resolve_benchmark(
    portfolio: &Portfolio,
    resolved_key: &str,
    benchmark: Option<&str>,
) -> Option<String> {
    if let Some(b) = benchmark {
        if !b.is_empty() {
            let trimmed = b.trim().to_ascii_uppercase();
            return if trimmed.is_empty()
                || nami_core::portfolio::validate_ticker_symbol(&trimmed).is_err()
            {
                None
            } else {
                Some(trimmed)
            };
        }
    }
    if let Some(ref b) = portfolio.benchmark {
        let trimmed = b.trim().to_ascii_uppercase();
        if !trimmed.is_empty() && nami_core::portfolio::validate_ticker_symbol(&trimmed).is_ok() {
            return Some(trimmed);
        }
    }
    sample_benchmark(resolved_key)
}

// ---------------------------------------------------------------------------
// Internal cache, MTM, beta, vintage, and result-assembly helpers
// ---------------------------------------------------------------------------

/// A stored result this build cannot read is a miss: the run is recomputed and overwrites it.
async fn cached_scenario_or_miss(
    deps: &ScenarioEngineDeps,
    key: &str,
    ttl_hours: u64,
) -> Option<ScenarioResult> {
    let stored = cached_json_or_miss(deps, key, ttl_hours).await?;
    serde_json::from_value(stored)
        .inspect_err(|err| tracing::warn!("Cached scenario unreadable ({err}) — recomputing"))
        .ok()
}

async fn cached_json_or_miss(
    deps: &ScenarioEngineDeps,
    key: &str,
    ttl_hours: u64,
) -> Option<Value> {
    let use_hot = deps.scenario_cache.uses_hot_lru();
    if use_hot {
        if let Some(hot) = deps.warm_cache.get_hot_scenario(key) {
            return Some(hot);
        }
    }
    match deps.scenario_cache.get_json(key, ttl_hours).await {
        Ok(Some(hit)) => {
            if use_hot {
                deps.warm_cache.put_hot_scenario(key, hit.clone());
            }
            Some(hit)
        }
        Ok(None) => None,
        Err(err) => {
            tracing::warn!("Scenario cache read unavailable ({err}) — recomputing");
            None
        }
    }
}

async fn put_json_best_effort(deps: &ScenarioEngineDeps, key: &str, result: &ScenarioResult) {
    let payload = match serde_json::to_value(result) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!("Scenario cache serialization failed ({err}) — serving uncached");
            return;
        }
    };
    if deps.scenario_cache.uses_hot_lru() {
        deps.warm_cache.put_hot_scenario(key, payload.clone());
    }
    if let Err(err) = deps.scenario_cache.put_json(key, &payload).await {
        tracing::warn!("Scenario cache write failed ({err}) — result served uncached");
    }
}

async fn apply_mtm(
    mut result: ScenarioResult,
    position_quantities: Option<&IndexMap<String, f64>>,
    portfolio_nav: Option<f64>,
    reporting_currency: Option<&str>,
    precomputed: Option<MarkResult>,
    market: &dyn MarketDataProvider,
) -> Result<ScenarioResult> {
    let currency = reporting_currency.unwrap_or("USD");
    if let Some(qtys) = non_empty_map(position_quantities) {
        let mark = match precomputed {
            Some(m) => m,
            None => mark_book(qtys, result.market_date, currency, market).await?,
        };
        result.portfolio_nav = Some(mark.nav);
        result.reporting_currency = Some(mark.reporting_currency);
        result.position_quantities = Some(qtys.clone());
        result.position_values = Some(mark.position_values);
        result.mark_prices = Some(mark.mark_prices);
        result.price_date_by_ticker = Some(mark.price_date_by_ticker);
        result.fx_rates = Some(mark.fx_rates);
        result.fx_date_by_currency = Some(mark.fx_date_by_currency);
        return Ok(result);
    }
    if let Some(nav) = portfolio_nav {
        result.portfolio_nav = Some(nav);
        result.reporting_currency = Some(currency.to_string());
    }
    Ok(result)
}

#[derive(Debug, Clone)]
pub(crate) struct FittedBookModel {
    basis: RelativeBasis,
    betas_rel: BetaMatrix,
    stats: IndexMap<String, TickerRegressionStats>,
    residuals: TimeSeriesMatrix,
}

fn estimate_betas_cash_aware(
    portfolio: &Portfolio,
    config: &Config,
    factor_returns: &TimeSeriesMatrix,
    ticker_returns: &TimeSeriesMatrix,
) -> Result<(
    BetaMatrix,
    IndexMap<String, TickerRegressionStats>,
    TimeSeriesMatrix,
)> {
    let (mut betas, stats, residuals) = estimate_betas_stats_and_residuals_tiered(
        ticker_returns,
        factor_returns,
        config.ridge_alpha,
        MIN_REGRESSION_WEEKS,
    )?;

    let mut missing: Vec<String> = portfolio
        .market_tickers()
        .into_iter()
        .filter(|t| betas.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "The market feed returned no data for these portfolio tickers: {missing:?}"
        )));
    }

    let n_factors = betas.factors.len();
    for tk in portfolio.holdings.keys() {
        if nami_core::portfolio::is_usd_cash_ticker(tk) && betas.ticker_index(tk).is_none() {
            // Inject all-zero USD-numeraire cash beta row (`CASH` or `CASH-USD`);
            // stats and residuals deliberately carry NO entry for USD cash sleeves.
            betas.tickers.push(tk.clone());
            betas.rows.push(vec![0.0_f64; n_factors]);
        }
    }

    Ok((betas, stats, residuals))
}

fn fit_book_model_in_relative_basis(
    portfolio: &Portfolio,
    config: &Config,
    factor_returns_abs: &TimeSeriesMatrix,
    ticker_returns: &TimeSeriesMatrix,
) -> Result<FittedBookModel> {
    let basis = fit_equity_relative_basis(factor_returns_abs)?;
    let factor_returns_rel = basis.transform_returns(factor_returns_abs);
    let (betas_rel, stats, residuals) =
        estimate_betas_cash_aware(portfolio, config, &factor_returns_rel, ticker_returns)?;
    Ok(FittedBookModel {
        basis,
        betas_rel,
        stats,
        residuals,
    })
}

fn apply_vintage_factor_filter(
    factor_returns: &mut TimeSeriesMatrix,
    factor_history: &mut Option<TimeSeriesMatrix>,
    factor_universe_desc: Option<&mut Vec<FactorPromptDescription>>,
) -> Vec<String> {
    if factor_returns.is_empty() {
        return Vec::new();
    }

    let (vintage_factors, mut dropped) =
        select_vintage_factors(factor_returns, MIN_REGRESSION_WEEKS);
    if !dropped.is_empty() && vintage_factors.n_cols() > 0 {
        *factor_returns = vintage_factors;
    }

    // `fetch_factor_returns_with_history` may already have dropped pre-launch
    // factors (such as XLC prior to 2018-06) before returning `factor_returns`.
    // Reconcile against the canonical universe so prompt descriptions, history,
    // and applied-shock filtering all reflect the same vintage subset.
    if factor_returns.n_cols() > 0 {
        let kept_set: HashSet<&str> = factor_returns.columns.iter().map(String::as_str).collect();
        for f in FACTORS {
            if !kept_set.contains(f.name) && !dropped.iter().any(|d| d == f.name) {
                dropped.push(f.name.to_string());
            }
        }
        dropped.sort();
        dropped.dedup();

        if !dropped.is_empty() {
            if let Some(hist) = factor_history.take() {
                let keep_hist: Vec<String> = factor_returns
                    .columns
                    .iter()
                    .filter(|c| hist.col_index(c).is_some())
                    .cloned()
                    .collect();
                if !keep_hist.is_empty() {
                    *factor_history = Some(hist.select_columns(&keep_hist, false));
                }
            }
            if let Some(descs) = factor_universe_desc {
                descs.retain(|d| kept_set.contains(d.name.as_str()));
            }
        }
    }

    dropped
}

fn round_4_ties_even(v: f64) -> f64 {
    let r = (v * 10_000.0).round_ties_even() / 10_000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn median_f64(values: &[f64]) -> f64 {
    debug_assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

fn median_i64(values: &[i64]) -> f64 {
    debug_assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] as f64 + sorted[mid] as f64) / 2.0
    }
}

fn build_per_event_records(
    returns_matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
) -> Result<Vec<AnalogEventReturns>> {
    let mut records = Vec::with_capacity(returns_matrix.event_ids.len());
    for (idx, event_id) in returns_matrix.event_ids.iter().enumerate() {
        let event = events.get(event_id).ok_or_else(|| {
            NamiError::Internal(format!("Event '{event_id}' missing from registry"))
        })?;
        let mut factor_returns = IndexMap::with_capacity(returns_matrix.factors.len());
        for (fi, factor) in returns_matrix.factors.iter().enumerate() {
            let v = returns_matrix.rows[idx][fi];
            factor_returns.insert(
                factor.clone(),
                if v.is_finite() {
                    Some(round_4_ties_even(v))
                } else {
                    None
                },
            );
        }
        records.push(AnalogEventReturns {
            event_id: event_id.clone(),
            window_calendar_days: (event.end_date - event.start_date).num_days(),
            factor_returns,
        });
    }
    Ok(records)
}

fn build_analog_replay(
    portfolio: &Portfolio,
    betas_rel: &BetaMatrix,
    basis: &RelativeBasis,
    returns_matrix: &EventReturnsMatrix,
) -> AnalogReplay {
    let mut entries = Vec::with_capacity(returns_matrix.event_ids.len());
    for (idx, event_id) in returns_matrix.event_ids.iter().enumerate() {
        let row_map = returns_matrix.row_map(idx);
        let (replay_pnl, covered) =
            analog_replay_pnl_in_basis(portfolio, betas_rel, basis, &row_map);
        entries.push(AnalogReplayEntry {
            event_id: event_id.clone(),
            replay_pnl,
            n_factors_covered: covered,
            n_factors_total: returns_matrix.factors.len(),
        });
    }
    let pnls: Vec<f64> = entries.iter().map(|e| e.replay_pnl).collect();
    let min_pnl = pnls.iter().copied().fold(f64::INFINITY, f64::min);
    let max_pnl = pnls.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let median_pnl = median_f64(&pnls);
    AnalogReplay {
        per_event: entries,
        min_pnl,
        median_pnl,
        max_pnl,
    }
}

fn build_pnl_uncertainty(
    residuals: Option<&TimeSeriesMatrix>,
    stats: &IndexMap<String, TickerRegressionStats>,
    holdings: &IndexMap<String, f64>,
    window_calendar_days: &[i64],
    horizon_weeks_override: Option<f64>,
) -> Option<PnLUncertainty> {
    let horizon_weeks = horizon_weeks_override
        .filter(|h| h.is_finite() && *h > 0.0)
        .or_else(|| {
            if window_calendar_days.is_empty() {
                None
            } else {
                Some(median_i64(window_calendar_days) / 7.0)
            }
        })?;
    let (weekly, band, method) = portfolio_idio_band_empirical(
        residuals,
        stats,
        holdings,
        horizon_weeks,
        MIN_REGRESSION_WEEKS,
    );
    Some(PnLUncertainty {
        band_1sigma: band,
        portfolio_idio_vol_weekly: weekly,
        horizon_weeks,
        idio_vol_method: Some(method.to_string()),
    })
}

fn build_regression_quality(
    stats: &IndexMap<String, TickerRegressionStats>,
    config: &Config,
) -> RegressionQuality {
    let by_ticker = stats
        .iter()
        .map(|(ticker, s)| {
            (
                ticker.clone(),
                TickerRegressionQuality {
                    r2: s.r2,
                    n_obs: s.n_obs,
                    idio_vol_weekly: s.idio_vol_weekly,
                    r2_adj: s.r2_adj,
                    p_eff: s.p_eff,
                },
            )
        })
        .collect();
    RegressionQuality {
        estimator: REGRESSION_ESTIMATOR_ID.to_string(),
        lookback_weeks: config.beta_lookback_weeks,
        alpha: config.ridge_alpha,
        min_obs: MIN_REGRESSION_WEEKS,
        by_ticker,
    }
}

async fn try_benchmark_overlay(
    mut result: ScenarioResult,
    benchmark_ticker: &str,
    deps: &ScenarioEngineDeps,
    prefetched_factor_returns: Option<&TimeSeriesMatrix>,
    prefetched_benchmark_returns: Option<&TimeSeriesMatrix>,
) -> Result<ScenarioResult> {
    let is_backdated = result.market_date < latest_market_date();
    let yf_end = if is_backdated {
        Some(checked_next_day(result.market_date)?)
    } else {
        None
    };

    let mut bench_holdings = IndexMap::new();
    bench_holdings.insert(benchmark_ticker.to_string(), 1.0);
    let bench_portfolio = Portfolio::new(benchmark_ticker, "Benchmark", bench_holdings, None)?;

    let owned_factor_returns;
    let factor_returns: &TimeSeriesMatrix = match prefetched_factor_returns {
        Some(fr) => fr,
        None => {
            let (fr, _) = if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await?
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await?
            };
            owned_factor_returns = fr;
            &owned_factor_returns
        }
    };
    let basis = fit_equity_relative_basis(factor_returns)?;

    let cached_betas = if !is_backdated && prefetched_benchmark_returns.is_none() {
        deps.warm_cache.get_cached_benchmark_betas(
            benchmark_ticker,
            result.market_date,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
            factor_returns,
        )
    } else {
        None
    };
    let bench_betas = match cached_betas {
        Some(b) => b,
        None => {
            let owned_bench_returns;
            let benchmark_returns: &TimeSeriesMatrix = match prefetched_benchmark_returns {
                Some(br) => br,
                None => {
                    let bench_prices = deps
                        .market
                        .fetch_weekly_prices(
                            &[benchmark_ticker.to_string()],
                            None,
                            yf_end,
                            Some(deps.config.beta_lookback_weeks),
                        )
                        .await?;
                    let local_bench = bench_prices.pct_change_weekly();
                    owned_bench_returns =
                        convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
                            .await?;
                    &owned_bench_returns
                }
            };

            let factor_returns_rel = basis.transform_returns(factor_returns);
            let (betas, _, _) = estimate_betas_cash_aware(
                &bench_portfolio,
                &deps.config,
                &factor_returns_rel,
                benchmark_returns,
            )?;

            if !is_backdated {
                deps.warm_cache.remember_benchmark_betas(
                    benchmark_ticker,
                    result.market_date,
                    deps.config.beta_lookback_weeks,
                    deps.config.ridge_alpha,
                    factor_returns,
                    betas.clone(),
                );
            }
            betas
        }
    };

    // Price benchmark on the exact same explicit relative-basis shocks as the portfolio
    // so active_return = portfolio_pnl - benchmark_pnl is apples-to-apples.
    let mut bench_shocks_abs: IndexMap<String, f64> = IndexMap::new();
    for fs in &result.factor_shocks {
        if bench_betas.factor_index(&fs.factor).is_some()
            && fs.shock.is_finite()
            && fs.shock.abs() > 1e-12
        {
            bench_shocks_abs.insert(fs.factor.clone(), fs.shock);
        }
    }
    let bench_shocks_priced =
        if bench_shocks_abs.contains_key(&basis.market) || basis.loadings.is_empty() {
            basis
                .to_relative(&bench_shocks_abs)
                .unwrap_or(bench_shocks_abs)
        } else {
            bench_shocks_abs
        };

    let bench_pnl = portfolio_pnl(
        &bench_portfolio,
        &bench_betas,
        &bench_shocks_priced,
        None,
        None,
    )?;
    let active_return = result.portfolio_pnl.total_pnl - bench_pnl.total_pnl;
    result.benchmark_ticker = Some(benchmark_ticker.to_string());
    result.benchmark_pnl = Some(bench_pnl);
    result.active_return = Some(active_return);
    Ok(result)
}

async fn benchmark_overlay(
    result: ScenarioResult,
    benchmark_ticker: Option<&str>,
    deps: &ScenarioEngineDeps,
    prefetched_factor_returns: Option<&TimeSeriesMatrix>,
    prefetched_benchmark_returns: Option<&TimeSeriesMatrix>,
) -> ScenarioResult {
    let Some(bt) = benchmark_ticker.filter(|s| !s.is_empty()) else {
        return result;
    };
    let fallback = result.clone();
    match try_benchmark_overlay(
        result,
        bt,
        deps,
        prefetched_factor_returns,
        prefetched_benchmark_returns,
    )
    .await
    {
        Ok(with_bench) => with_bench,
        Err(err) => {
            tracing::warn!("Benchmark overlay unavailable for {bt}: {err}");
            fallback
        }
    }
}

mod adjust;
mod analytics;
mod deterministic;
mod horizon;
mod orchestrator;

#[allow(unused_imports)]
pub use adjust::*;
#[allow(unused_imports)]
pub use analytics::*;
#[allow(unused_imports)]
pub use deterministic::*;
#[allow(unused_imports)]
pub use horizon::*;
#[allow(unused_imports)]
pub use orchestrator::*;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
