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
use nami_core::samples::{scenario_fallback_events, scenario_fallback_tags, SAMPLE_SCENARIOS};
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
use nami_data::{convert_weekly_returns_to_usd, fetch_regime_indicators, mark_book, WarmCache};
use nami_math::{
    analog_replay_pnl_in_basis, build_market_regime_context, build_universe_fitting_portfolio,
    complete_and_score_shocks, compute_envelope_from_matrix, compute_horizon_path,
    compute_reverse_stress, compute_risk_analytics, compute_rolling_horizon_envelope,
    compute_severity_ladder_coherent, empirical_shocks_for_tags, envelope_from_map,
    envelope_to_map, estimate_betas_stats_and_residuals_tiered, fit_equity_relative_basis,
    generate_risk_diagnostics_with_cov, localize_diagnostics_ja, merge_jgb_macro_context,
    optimize_portfolio_math_extended, portfolio_idio_band_empirical, portfolio_pnl,
    portfolio_pnl_direct_relative, scenario_inputs_from_stress_pack, score_stress_pack_in_basis,
    select_vintage_factors, shrunk_covariance, validate_factor_overrides,
    validate_horizon_proposal, validate_shock_proposal, warm_full_conditional_explainer,
    ExecutablePlanInput, GroupWeightBound, HorizonPathComputeInput, OptimizePortfolioInput,
    OptimizerScenarioInput, RelativeBasis, RiskAnalyticsInput, StressScenarioSpec,
    DEFAULT_MIN_BACKGROUND_ROWS,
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

    let cached_betas = if !is_backdated && prefetched_benchmark_returns.is_none() {
        deps.warm_cache.get_cached_benchmark_betas(
            benchmark_ticker,
            result.market_date,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
        )
    } else {
        None
    };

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

// ---------------------------------------------------------------------------
// Primary scenario orchestrator
// ---------------------------------------------------------------------------

/// End-to-end scenario pipeline: cache check, optional MTM marking, concurrent
/// market/regime/benchmark fetch, background FX + beta + explainer preparation,
/// Gemini analog selection & two-step shock proposal, attribution, diagnostics,
/// canonical caching, and post-cache MTM + benchmark overlays.
pub async fn run_scenario(
    deps: &ScenarioEngineDeps,
    gemini: &GeminiService,
    req: &RunScenarioRequest,
    progress: &dyn ProgressSink,
) -> Result<ScenarioResult> {
    // 1. Single live-date anchor so runs crossing 16:00 ET stay self-consistent.
    let live_as_of = latest_market_date();
    let requested_as_of = req.market_date.unwrap_or(live_as_of);
    if requested_as_of < nami_core::calendar::min_market_date() {
        return Err(NamiError::Validation(format!(
            "as_of_date ({requested_as_of}) is earlier than the minimum supported market date ({}).",
            nami_core::calendar::min_market_date()
        )));
    }
    let effective_as_of = resolve_effective_market_date(requested_as_of, live_as_of);
    let is_backdated = effective_as_of < live_as_of;
    let use_analog_only = is_backdated || req.pinned_event_ids.is_some();

    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());

    // 2. Cache check.
    progress.stage("cache_check", "start");
    let key = compute_scenario_cache_key_for_effective_date(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        effective_as_of,
        req.position_quantities.as_ref(),
        req.pinned_event_ids.as_deref(),
        req.language,
    )?;

    // 3. Hot LRU -> GCS cache lookup unless skip_cache.
    if !req.skip_cache {
        let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
        if let Some(cached_val) = cached_json_or_miss(deps, &key, ttl_hours).await {
            let cached_result: ScenarioResult =
                serde_json::from_value(cached_val).map_err(|e| {
                    NamiError::Internal(format!(
                        "Cached scenario payload could not be decoded: {e}"
                    ))
                })?;
            progress.stage("cache_hit", "done");
            progress.cache_hit(true);
            let qty_for_mtm = non_empty_map(req.position_quantities.as_ref())
                .or_else(|| non_empty_map(cached_result.position_quantities.as_ref()))
                .cloned();
            let ccy_for_mtm = req
                .reporting_currency
                .as_deref()
                .or(cached_result.reporting_currency.as_deref())
                .map(ToString::to_string);
            let marked = apply_mtm(
                cached_result,
                qty_for_mtm.as_ref(),
                req.portfolio_nav,
                ccy_for_mtm.as_deref(),
                None,
                deps.market.as_ref(),
            )
            .await?;
            return Ok(
                benchmark_overlay(marked, benchmark_ticker.as_deref(), deps, None, None).await,
            );
        }
    }
    progress.cache_hit(false);
    progress.stage("cache_check", "done");

    // 4. Pre-LLM MTM marking (fail-closed) when position_quantities is supplied.
    let mut portfolio_obj = req.portfolio.clone();
    let active_quantities = non_empty_map(req.position_quantities.as_ref());
    let mut mark_result: Option<MarkResult> = None;
    if let Some(qtys) = active_quantities {
        let ccy = req.reporting_currency.as_deref().unwrap_or("USD");
        let mr = mark_book(qtys, effective_as_of, ccy, deps.market.as_ref()).await?;
        portfolio_obj = Portfolio::new(
            portfolio_obj.name,
            portfolio_obj.description,
            mr.weights.clone(),
            portfolio_obj.benchmark,
        )?;
        mark_result = Some(mr);
    }

    // 5. Event registry (end-date filtered when backdated).
    let full_events = load_events()?;
    let (events, analog_summaries) = if is_backdated {
        let filtered = filter_events_as_of(full_events, effective_as_of);
        if filtered.len() < MIN_ELIGIBLE_ANALOG_EVENTS {
            return Err(NamiError::Validation(format!(
                "Backdating to {} leaves only {} eligible historical analogs \
(minimum {MIN_ELIGIBLE_ANALOG_EVENTS} required). Try a more recent as-of date.",
                effective_as_of.format("%Y-%m-%d"),
                filtered.len(),
            )));
        }
        let summaries = summarize_events(&filtered);
        (filtered, summaries)
    } else {
        (full_events.clone(), summarize_events(full_events))
    };

    let mut factor_universe_desc = factor_prompt_descriptions(None);
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

    // 6. Concurrent market fetch (portfolio prices, benchmark background task,
    //    factor returns+history, and fail-open regime indicators).
    progress.stage("market", "start");
    let benchmark_handle: Option<AbortOnDrop<Result<TimeSeriesMatrix>>> =
        benchmark_ticker.clone().map(|bt| {
            let market = Arc::clone(&deps.market);
            let lookback = deps.config.beta_lookback_weeks;
            AbortOnDrop::new(tokio::spawn(async move {
                market
                    .fetch_weekly_prices(&[bt], None, yf_end, Some(lookback))
                    .await
            }))
        });

    let market_tickers = portfolio_obj.market_tickers();
    let (prices_res, factors_res, regime_prices, fred_curves, jgb_curves) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
        async {
            if is_backdated {
                fetch_regime_indicators(yf_end, REGIME_LOOKBACK_WEEKS, deps.market.as_ref()).await
            } else {
                deps.warm_cache
                    .get_regime_indicators(REGIME_LOOKBACK_WEEKS, deps.market.as_ref())
                    .await
            }
        },
        deps.warm_cache.get_fred_macro_curves(),
        deps.warm_cache.get_jgb_macro_curves(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;

    // 7. Pre-2019 vintage factor dropping when backdated.
    let vintage_dropped_factors = if is_backdated {
        apply_vintage_factor_filter(
            &mut factor_returns,
            &mut factor_history,
            Some(&mut factor_universe_desc),
        )
    } else {
        Vec::new()
    };

    // 8. Market regime context snapshot (including vintage-safe US FRED + Japan MOF JGB curves).
    let market_context = merge_jgb_macro_context(
        build_market_regime_context(
            effective_as_of,
            Some(&factor_returns),
            Some(&ticker_prices),
            Some(&portfolio_obj.holdings),
            regime_prices.as_ref(),
            fred_curves.as_ref(),
        ),
        jgb_curves.as_ref(),
        effective_as_of,
    );
    progress.stage("market", "done");

    // 9. Background engine-prep task overlapping the Gemini chain.
    let prep_portfolio = portfolio_obj.clone();
    let prep_config = deps.config.clone();
    let prep_market = Arc::clone(&deps.market);
    let prep_factor_returns = factor_returns.clone();
    let prep_factor_history = factor_history.clone();

    let betas_handle: AbortOnDrop<Result<FittedBookModel>> =
        AbortOnDrop::new(tokio::spawn(async move {
            let local_returns = ticker_prices.pct_change_weekly();
            let t_returns =
                convert_weekly_returns_to_usd(&local_returns, prep_market.as_ref(), yf_end).await?;
            tokio::task::spawn_blocking(move || {
                let model = fit_book_model_in_relative_basis(
                    &prep_portfolio,
                    &prep_config,
                    &prep_factor_returns,
                    &t_returns,
                )?;
                if let Some(ref hist) = prep_factor_history {
                    let rel_hist = model.basis.transform_returns(hist);
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        warm_full_conditional_explainer(
                            &model.betas_rel,
                            &prep_portfolio.holdings,
                            &rel_hist,
                            DEFAULT_MIN_BACKGROUND_ROWS,
                        );
                    }));
                }
                Ok(model)
            })
            .await
            .map_err(|e| NamiError::Internal(format!("Beta preparation task failed: {e}")))?
        }));

    // 10. Analog selection (pinned or LLM) + registry & cardinality validation.
    progress.stage("analogs", "start");
    let (selected_events, selected_ids) = if let Some(ref pinned) = req.pinned_event_ids {
        let ids = pinned.clone();
        let selections: Vec<AnalogSelection> = ids
            .iter()
            .map(|eid| AnalogSelection {
                event_id: eid.clone(),
                why_relevant: "Pinned from the source scenario (fixed-context decomposition)."
                    .to_string(),
            })
            .collect();
        (selections, ids)
    } else {
        let analog_out = gemini
            .select_analogs(
                &req.scenario_text,
                &analog_summaries,
                market_context.as_ref(),
                req.language.as_str(),
            )
            .await?;
        let ids: Vec<String> = analog_out
            .selected_events
            .iter()
            .map(|a| a.event_id.clone())
            .collect();
        (analog_out.selected_events, ids)
    };

    let unknown_ids: Vec<String> = selected_ids
        .iter()
        .filter(|eid| !events.contains_key(eid.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !unknown_ids.is_empty() {
        let prefix = if is_backdated { "backdated " } else { "" };
        return Err(NamiError::Validation(format!(
            "Analog selector returned event ids not in the {prefix}registry: {unknown_ids:?}. Please re-run the scenario."
        )));
    }

    let unique_ids: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
    if !(MIN_SELECTED_ANALOGS..=MAX_SELECTED_ANALOGS).contains(&unique_ids.len()) {
        return Err(NamiError::Validation(format!(
            "Analog selection must contain {MIN_SELECTED_ANALOGS} to {MAX_SELECTED_ANALOGS} unique events; got {}. Please re-run the scenario.",
            unique_ids.len(),
        )));
    }
    progress.stage("analogs", "done");

    // 11. Empirical envelope & per-event returns.
    progress.stage("envelope", "start");
    let returns_matrix = deps
        .warm_cache
        .get_selected_event_returns_matrix(&selected_ids, &events, deps.market.as_ref())
        .await?;
    let envelope = compute_envelope_from_matrix(&returns_matrix);
    let per_event_returns = build_per_event_records(&returns_matrix, &events)?;
    progress.stage("envelope", "done");

    // 12. Grounded or analog-only narrative + structured shock extraction.
    progress.stage("narrative", "start");
    let selected_analog_summaries: Option<Vec<EventSummary>> = if use_analog_only {
        Some(
            selected_ids
                .iter()
                .filter_map(|eid| events.get(eid))
                .map(|e| EventSummary {
                    id: e.id.clone(),
                    name: e.name.clone(),
                    start_date: e.start_date.format("%Y-%m-%d").to_string(),
                    end_date: e.end_date.format("%Y-%m-%d").to_string(),
                    tags: e.tags.clone(),
                    description: e.description.clone(),
                })
                .collect(),
        )
    } else {
        None
    };

    let propose_req = ProposeShocksRequest {
        scenario_text: &req.scenario_text,
        portfolio: &portfolio_obj,
        factor_universe_descriptions: &factor_universe_desc,
        envelope: &envelope,
        analog_grounded: use_analog_only,
        as_of_date: if use_analog_only {
            Some(effective_as_of)
        } else {
            None
        },
        selected_analog_events: selected_analog_summaries.as_deref(),
        per_event_returns: Some(&per_event_returns),
        market_context: market_context.as_ref(),
        language: req.language.as_str(),
    };
    let (shock_out, citations) = gemini
        .propose_shocks_with_retry(
            &propose_req,
            |output| validate_shock_proposal(output, &envelope, &portfolio_obj),
            1,
        )
        .await?;
    progress.stage("narrative", "done");

    // 13. Join background betas & compute analog replay in the relative basis.
    progress.stage("betas", "start");
    let model = betas_handle
        .join()
        .await
        .map_err(|e| NamiError::Internal(format!("Beta preparation task join failed: {e}")))??;
    let analog_replay = build_analog_replay(
        &portfolio_obj,
        &model.betas_rel,
        &model.basis,
        &returns_matrix,
    );
    progress.stage("betas", "done");

    // 14. Attribution & completed pricing (filter vintage-dropped factors, strip CASH periphery).
    progress.stage("attribution", "start");
    let vintage_dropped_set: HashSet<&str> =
        vintage_dropped_factors.iter().map(String::as_str).collect();
    let mut applied_factor_shocks: IndexMap<String, f64> = IndexMap::new();
    for fs in &shock_out.factor_shocks {
        if !vintage_dropped_set.contains(fs.factor.as_str())
            || model.betas_rel.factor_index(&fs.factor).is_some()
        {
            applied_factor_shocks.insert(fs.factor.clone(), fs.shock);
        }
    }
    let mut applied_periphery_shocks: IndexMap<String, f64> = IndexMap::new();
    for ps in &shock_out.periphery_shocks {
        if ps.ticker != CASH_TICKER {
            applied_periphery_shocks.insert(ps.ticker.clone(), ps.shock);
        }
    }

    let window_days: Vec<i64> = per_event_returns
        .iter()
        .map(|r| r.window_calendar_days)
        .collect();
    let pnl_uncertainty = build_pnl_uncertainty(
        Some(&model.residuals),
        &model.stats,
        &portfolio_obj.holdings,
        &window_days,
        shock_out.horizon_weeks,
    );
    let horizon_weeks = pnl_uncertainty
        .as_ref()
        .map(|u| u.horizon_weeks)
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(4.0);

    let full_cov_pair = shrunk_covariance(&factor_returns).ok();

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_betas = model.betas_rel.clone();
    let pnl_basis = model.basis.clone();
    let pnl_history = factor_history.clone();
    let pnl_cov_pair = full_cov_pair.clone();
    let (portfolio_pnl_model, shock_completion) = tokio::task::spawn_blocking(move || {
        let cov_ref = pnl_cov_pair.as_ref().map(|(c, _)| c);
        let delta = pnl_cov_pair.as_ref().map(|(_, d)| *d).unwrap_or(0.0);
        let direct = portfolio_pnl_direct_relative(
            &pnl_portfolio,
            &pnl_betas,
            &pnl_basis,
            &applied_factor_shocks,
            Some(&applied_periphery_shocks),
            pnl_history.as_ref(),
            cov_ref,
            delta,
            horizon_weeks,
        )?;
        Ok::<_, NamiError>((direct.pnl, direct.completion))
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Attribution task join failed: {e}")))??;
    progress.stage("attribution", "done");

    // 15. Analytical summary blocks & diagnostics.
    let factor_envelope = envelope_to_map(&envelope);
    let regression_quality = build_regression_quality(&model.stats, &deps.config);
    let severity_ladder = compute_severity_ladder_coherent(
        portfolio_pnl_model.total_pnl,
        &shock_out.factor_shocks,
        &factor_envelope,
        shock_out.mild_scale,
        shock_out.severe_scale,
    );
    let mut risk_diagnostics = generate_risk_diagnostics_with_cov(
        &shock_out.factor_shocks,
        &envelope,
        factor_history.as_ref(),
        full_cov_pair.as_ref().map(|(c, _)| c),
        &portfolio_pnl_model,
        Some(&portfolio_obj.holdings),
        Some(&shock_out.periphery_shocks),
        Some(&regression_quality),
        Some(&analog_replay),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );
    if req.language == SupportedLanguage::Ja {
        localize_diagnostics_ja(&mut risk_diagnostics);
    }

    // 16. Canonical return-space result (no MTM dollar outputs or benchmark overlay).
    let canonical = ScenarioResult {
        scenario_text: req.scenario_text.clone(),
        market_date: effective_as_of,
        portfolio_key: req.portfolio_key.clone(),
        portfolio_name: portfolio_obj.name.clone(),
        portfolio_holdings: portfolio_obj.holdings.clone(),
        analogs_selected: selected_events,
        factor_shocks: shock_out.factor_shocks,
        periphery_shocks: shock_out.periphery_shocks,
        narrative: shock_out.narrative,
        citations,
        factor_envelope,
        portfolio_pnl: portfolio_pnl_model,
        narrative_shapley: None,
        adjustment_history: Vec::new(),
        risk_diagnostics,
        regression_quality: Some(regression_quality),
        analog_event_returns: Some(per_event_returns),
        analog_replay: Some(analog_replay),
        pnl_uncertainty,
        severity_ladder: Some(severity_ladder),
        requested_as_of_date: Some(requested_as_of),
        narrative_mode: if use_analog_only {
            NarrativeMode::AnalogOnly
        } else {
            NarrativeMode::Grounded
        },
        selected_event_ids: selected_ids,
        portfolio_nav: None,
        reporting_currency: if active_quantities.is_some() {
            Some(
                req.reporting_currency
                    .clone()
                    .unwrap_or_else(|| "USD".to_string()),
            )
        } else {
            None
        },
        position_quantities: active_quantities.cloned(),
        position_values: None,
        mark_prices: None,
        price_date_by_ticker: None,
        fx_rates: None,
        fx_date_by_currency: None,
        benchmark_ticker: None,
        benchmark_pnl: None,
        active_return: None,
        language: req.language,
        shock_completion,
    };

    put_json_best_effort(deps, &key, &canonical).await;

    // 17. Post-cache MTM & fail-open benchmark overlays.
    let marked = apply_mtm(
        canonical,
        active_quantities,
        req.portfolio_nav,
        req.reporting_currency.as_deref(),
        mark_result,
        deps.market.as_ref(),
    )
    .await?;

    let mut benchmark_returns: Option<TimeSeriesMatrix> = None;
    let mut benchmark_failed = false;
    if let Some(handle) = benchmark_handle {
        match handle.join().await {
            Ok(Ok(bench_prices)) => {
                let local_bench = bench_prices.pct_change_weekly();
                match convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
                    .await
                {
                    Ok(usd_bench) => benchmark_returns = Some(usd_bench),
                    Err(err) => {
                        tracing::warn!(
                            "Benchmark FX conversion unavailable for {:?}: {err}",
                            benchmark_ticker
                        );
                        benchmark_failed = true;
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    "Benchmark price fetch unavailable for {:?}: {err}",
                    benchmark_ticker
                );
                benchmark_failed = true;
            }
            Err(join_err) => {
                tracing::warn!(
                    "Benchmark price fetch task failed for {:?}: {join_err}",
                    benchmark_ticker
                );
                benchmark_failed = true;
            }
        }
    }
    if benchmark_failed {
        return Ok(marked);
    }

    Ok(benchmark_overlay(
        marked,
        benchmark_ticker.as_deref(),
        deps,
        Some(&factor_returns),
        benchmark_returns.as_ref(),
    )
    .await)
}

// ---------------------------------------------------------------------------
// Iterative shock adjustment
// ---------------------------------------------------------------------------

/// Apply a manual or LLM-assisted shock edit to a cached canonical scenario.
///
/// Re-fetches the trusted canonical by `cache_key`, enforces exact XOR between
/// `overrides` and `adjustment_text`, recomputes betas/P&L under vintage-matched
/// market data, preserves narrative/citations/analogs/periphery/envelope/replay
/// byte-for-byte, and NEVER caches the derived result.
pub async fn adjust_scenario_shocks(
    deps: &ScenarioEngineDeps,
    gemini: &GeminiService,
    req: &AdjustScenarioRequest,
) -> Result<ScenarioResult> {
    if req.overrides.is_some() == req.adjustment_text.is_some() {
        return Err(NamiError::Validation(
            "Exactly one of `overrides` or `adjustment_text` must be set.".to_string(),
        ));
    }

    // Validate cache_key format before touching the hot LRU or persistent cache.
    nami_data::validate_document_id(&req.cache_key)
        .map_err(|_| NamiError::Validation("Invalid cache_key format.".to_string()))?;

    // Required canonical lookup: backend outages surface distinctly as
    // ScenarioCacheUnavailable rather than Expired.
    let use_hot = deps.scenario_cache.uses_hot_lru();
    let mut cached_opt = if use_hot {
        deps.warm_cache.get_hot_scenario(&req.cache_key)
    } else {
        None
    };
    if cached_opt.is_none() {
        let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
        match deps
            .scenario_cache
            .get_json(&req.cache_key, ttl_hours)
            .await
        {
            Ok(hit) => {
                if let Some(ref val) = hit {
                    if use_hot {
                        deps.warm_cache
                            .put_hot_scenario(&req.cache_key, val.clone());
                    }
                }
                cached_opt = hit;
            }
            Err(err) => {
                return Err(NamiError::ScenarioCacheUnavailable(format!(
                    "Scenario cache unavailable: {err}"
                )));
            }
        }
    }
    let Some(cached_val) = cached_opt else {
        return Err(NamiError::Expired(
            "Scenario cache entry has expired; please re-run the scenario.".to_string(),
        ));
    };
    let canonical: ScenarioResult = serde_json::from_value(cached_val).map_err(|e| {
        NamiError::Internal(format!("Cached scenario payload could not be decoded: {e}"))
    })?;

    // Reconstruct portfolio from canonical holdings for ALL books (sample & custom).
    let portfolio_obj = Portfolio::new(
        canonical.portfolio_name.clone(),
        "Canonical portfolio (reconstructed for adjustment)",
        canonical.portfolio_holdings.clone(),
        canonical
            .benchmark_ticker
            .clone()
            .or_else(|| sample_benchmark(&canonical.portfolio_key)),
    )?;
    let benchmark_ticker = resolve_benchmark(
        &portfolio_obj,
        &canonical.portfolio_key,
        req.benchmark.as_deref(),
    );

    let canonical_shocks: IndexMap<String, f64> = canonical
        .factor_shocks
        .iter()
        .map(|fs| (fs.factor.clone(), fs.shock))
        .collect();

    let canonical_envelope = envelope_from_map(&canonical.factor_envelope);

    let (kind, prompt_text, new_shocks, new_reasonings) = if let Some(ref overrides) = req.overrides
    {
        let errors = validate_factor_overrides(&canonical, overrides);
        if !errors.is_empty() {
            return Err(NamiError::Validation(format!(
                "Override validation failed: {}",
                errors.join(" | ")
            )));
        }
        let mut reasonings = IndexMap::new();
        for (factor, &val) in overrides {
            if canonical_shocks.get(factor).copied() != Some(val) {
                let formatted = match factor_unit_for_column(factor) {
                    FactorReturnUnit::YieldChange => format!("{:+.0} bps", val * 10_000.0),
                    _ => format!("{val:.4}"),
                };
                reasonings.insert(
                    factor.clone(),
                    format!("Manual override: {factor} set to {formatted}."),
                );
            }
        }
        (
            ShockAdjustmentKind::Manual,
            None,
            overrides.clone(),
            reasonings,
        )
    } else {
        let adjustment_text = req.adjustment_text.as_deref().unwrap_or("");
        let factor_universe_desc = factor_prompt_descriptions(None);
        let patch = gemini
            .propose_shock_edit(
                &canonical.factor_shocks,
                adjustment_text,
                &canonical_envelope,
                &factor_universe_desc,
                canonical.language.as_str(),
            )
            .await?;

        if patch.scope == ShockEditScope::RerunRequired {
            let reason = patch
                .rejection_reason
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    "This adjustment changes the scenario; please rerun with new text.".to_string()
                });
            return Err(NamiError::RerunRequired(reason));
        }

        let mut merged_shocks = canonical_shocks.clone();
        let mut reasonings = IndexMap::new();
        for edit in patch.edits {
            merged_shocks.insert(edit.factor.clone(), edit.new_shock);
            reasonings.insert(edit.factor, edit.reasoning);
        }

        let errors = validate_factor_overrides(&canonical, &merged_shocks);
        if !errors.is_empty() {
            return Err(NamiError::Validation(format!(
                "Patch validation failed: {}",
                errors.join(" | ")
            )));
        }

        (
            ShockAdjustmentKind::Prompt,
            Some(adjustment_text.to_string()),
            merged_shocks,
            reasonings,
        )
    };

    // Vintage-controlled market refetch.
    let canonical_is_backdated = canonical.market_date < latest_market_date();
    let yf_end = if canonical_is_backdated {
        Some(checked_next_day(canonical.market_date)?)
    } else {
        None
    };

    let market_tickers = portfolio_obj.market_tickers();
    let (prices_res, factors_res, bench_res) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
        async {
            match benchmark_ticker.as_deref() {
                Some(bt) => Some(
                    deps.market
                        .fetch_weekly_prices(
                            &[bt.to_string()],
                            None,
                            yf_end,
                            Some(deps.config.beta_lookback_weeks),
                        )
                        .await,
                ),
                None => None,
            }
        },
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;

    let adj_dropped_factors: HashSet<String> = if canonical_is_backdated {
        apply_vintage_factor_filter(&mut factor_returns, &mut factor_history, None)
            .into_iter()
            .collect()
    } else {
        HashSet::new()
    };

    let mut adj_benchmark_returns: Option<TimeSeriesMatrix> = None;
    let mut adj_benchmark_failed = false;
    if let Some(res) = bench_res {
        match res {
            Ok(bench_prices) => {
                let local_bench = bench_prices.pct_change_weekly();
                match convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
                    .await
                {
                    Ok(usd_bench) => adj_benchmark_returns = Some(usd_bench),
                    Err(err) => {
                        tracing::warn!(
                            "Benchmark FX conversion unavailable for {:?} during adjust: {err}",
                            benchmark_ticker
                        );
                        adj_benchmark_failed = true;
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    "Benchmark price fetch unavailable for {:?} during adjust: {err}",
                    benchmark_ticker
                );
                adj_benchmark_failed = true;
            }
        }
    }

    let local_returns = ticker_prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    let periph_map: IndexMap<String, f64> = canonical
        .periphery_shocks
        .iter()
        .filter(|ps| ps.ticker != CASH_TICKER)
        .map(|ps| (ps.ticker.clone(), ps.shock))
        .collect();

    let window_days: Vec<i64> = canonical
        .analog_event_returns
        .as_ref()
        .map(|recs| recs.iter().map(|r| r.window_calendar_days).collect())
        .unwrap_or_default();
    let canonical_horizon_override = canonical
        .pnl_uncertainty
        .as_ref()
        .map(|u| u.horizon_weeks)
        .filter(|h| h.is_finite() && *h > 0.0);
    let horizon_weeks = canonical_horizon_override
        .or_else(|| {
            if window_days.is_empty() {
                None
            } else {
                Some(median_i64(&window_days) / 7.0)
            }
        })
        .unwrap_or(4.0);

    let full_cov_pair = shrunk_covariance(&factor_returns).ok();

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_config = deps.config.clone();
    let pnl_factor_returns = factor_returns.clone();
    let pnl_factor_history = factor_history.clone();
    let pnl_new_shocks = new_shocks.clone();
    let pnl_cov_pair = full_cov_pair.clone();

    let (model, portfolio_pnl_model, shock_completion) = tokio::task::spawn_blocking(move || {
        let model = fit_book_model_in_relative_basis(
            &pnl_portfolio,
            &pnl_config,
            &pnl_factor_returns,
            &ticker_returns,
        )?;
        let mut applied_shocks = IndexMap::new();
        for (factor, val) in &pnl_new_shocks {
            if !adj_dropped_factors.contains(factor)
                || model.betas_rel.factor_index(factor).is_some()
            {
                applied_shocks.insert(factor.clone(), *val);
            }
        }
        let cov_ref = pnl_cov_pair.as_ref().map(|(c, _)| c);
        let delta = pnl_cov_pair.as_ref().map(|(_, d)| *d).unwrap_or(0.0);
        let direct = portfolio_pnl_direct_relative(
            &pnl_portfolio,
            &model.betas_rel,
            &model.basis,
            &applied_shocks,
            Some(&periph_map),
            pnl_factor_history.as_ref(),
            cov_ref,
            delta,
            horizon_weeks,
        )?;
        Ok::<_, NamiError>((model, direct.pnl, direct.completion))
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Adjustment computation task failed: {e}")))??;

    let new_factor_shocks: Vec<FactorShock> = canonical
        .factor_shocks
        .iter()
        .map(|fs| {
            let new_val = new_shocks.get(&fs.factor).copied().unwrap_or(fs.shock);
            FactorShock {
                factor: fs.factor.clone(),
                shock: new_val,
                reasoning: new_reasonings
                    .get(&fs.factor)
                    .cloned()
                    .unwrap_or_else(|| fs.reasoning.clone()),
            }
        })
        .collect();

    let mut changed: IndexMap<String, Vec<f64>> = IndexMap::new();
    for fs in &canonical.factor_shocks {
        let old_val = canonical_shocks[&fs.factor];
        let new_val = new_shocks.get(&fs.factor).copied().unwrap_or(old_val);
        if new_val != old_val {
            changed.insert(fs.factor.clone(), vec![old_val, new_val]);
        }
    }

    let new_entry = ShockAdjustment {
        kind,
        prompt_text,
        timestamp: Utc::now(),
        changed_factors: changed,
    };

    let regression_quality = build_regression_quality(&model.stats, &deps.config);
    let pnl_uncertainty = build_pnl_uncertainty(
        Some(&model.residuals),
        &model.stats,
        &canonical.portfolio_holdings,
        &window_days,
        canonical_horizon_override,
    );
    let severity_ladder = compute_severity_ladder_coherent(
        portfolio_pnl_model.total_pnl,
        &new_factor_shocks,
        &canonical.factor_envelope,
        canonical
            .severity_ladder
            .as_ref()
            .and_then(|l| l.mild_scale),
        canonical
            .severity_ladder
            .as_ref()
            .and_then(|l| l.severe_scale),
    );
    let mut risk_diagnostics = generate_risk_diagnostics_with_cov(
        &new_factor_shocks,
        &canonical_envelope,
        factor_history.as_ref(),
        full_cov_pair.as_ref().map(|(c, _)| c),
        &portfolio_pnl_model,
        Some(&canonical.portfolio_holdings),
        Some(&canonical.periphery_shocks),
        Some(&regression_quality),
        canonical.analog_replay.as_ref(),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );
    if canonical.language == SupportedLanguage::Ja {
        localize_diagnostics_ja(&mut risk_diagnostics);
    }

    // Clone canonical so narrative, citations, analogs, periphery, envelope,
    // analog_event_returns, analog_replay, selected_event_ids, narrative_mode,
    // and language stay byte-for-byte identical. NEVER cache adjusted results.
    let mut adjusted = canonical;
    adjusted.factor_shocks = new_factor_shocks;
    adjusted.portfolio_pnl = portfolio_pnl_model;
    adjusted.risk_diagnostics = risk_diagnostics;
    adjusted.regression_quality = Some(regression_quality);
    adjusted.pnl_uncertainty = pnl_uncertainty;
    adjusted.severity_ladder = Some(severity_ladder);
    adjusted.shock_completion = shock_completion;
    adjusted.adjustment_history.push(new_entry);

    let qty_for_mtm = adjusted.position_quantities.clone();
    let ccy_for_mtm = adjusted.reporting_currency.clone();
    let marked = apply_mtm(
        adjusted,
        qty_for_mtm.as_ref(),
        None,
        ccy_for_mtm.as_deref(),
        None,
        deps.market.as_ref(),
    )
    .await?;

    if adj_benchmark_failed {
        return Ok(marked);
    }

    Ok(benchmark_overlay(
        marked,
        benchmark_ticker.as_deref(),
        deps,
        Some(&factor_returns),
        adj_benchmark_returns.as_ref(),
    )
    .await)
}

// ---------------------------------------------------------------------------
// LLM-free analytics surfaces
// ---------------------------------------------------------------------------

fn build_engine_run_manifest(
    requested_as_of: Option<NaiveDate>,
    effective_factor_date: &str,
    valuation_manifest: Option<&RunManifest>,
    valuation_currency: &str,
    events_ver: Option<String>,
    curated_snapshot_as_of: Option<String>,
    holdings: &IndexMap<String, f64>,
) -> RunManifest {
    let mut manifest = if let Some(base) = valuation_manifest {
        let mut m = base.clone();
        if m.requested_as_of_date.is_none() {
            m.requested_as_of_date = requested_as_of.map(|d| d.format("%Y-%m-%d").to_string());
        }
        m.effective_factor_date = Some(effective_factor_date.to_string());
        if events_ver.is_some() {
            m.events_version = events_ver;
        }
        if curated_snapshot_as_of.is_some() {
            m.curated_snapshot_as_of = curated_snapshot_as_of;
        }
        m
    } else {
        let mut pairs: Vec<String> = holdings
            .iter()
            .map(|(k, v)| format!("{}={:.10}", k.to_ascii_uppercase(), v))
            .collect();
        pairs.sort();
        let pin_raw = format!(
            "{}|{}|{}|{}",
            valuation_currency,
            effective_factor_date,
            REGRESSION_ESTIMATOR_ID,
            pairs.join(",")
        );
        let pin_hash = nami_core::hashing::sha256_hex_16(&pin_raw);
        RunManifest {
            requested_as_of_date: requested_as_of.map(|d| d.format("%Y-%m-%d").to_string()),
            effective_pricing_date: None,
            effective_fx_date: None,
            effective_factor_date: Some(effective_factor_date.to_string()),
            holdings_basis: "portfolio_weights".to_string(),
            holdings_as_of_date: None,
            market_timezone: "America/New_York".to_string(),
            valuation_currency: valuation_currency.to_string(),
            factor_universe_version: factor_universe_version().to_string(),
            regression_estimator: REGRESSION_ESTIMATOR_ID.to_string(),
            events_version: events_ver,
            curated_snapshot_as_of,
            holdings_snapshot_id: None,
            market_snapshot_id: Some(format!("fac-{effective_factor_date}-{valuation_currency}")),
            input_pin_hash: pin_hash,
            pricing_coverage_pct: None,
            risk_model_coverage_pct: None,
            proxy_coverage_pct: None,
            unmodeled_exposure_pct: None,
            unknown_value_count: 0,
            price_date_by_ticker: IndexMap::new(),
            fx_date_by_currency: IndexMap::new(),
            affected_instruments: Vec::new(),
            assumptions: Vec::new(),
        }
    };

    if let Some(ref pricing_d) = manifest.effective_pricing_date {
        if pricing_d != effective_factor_date {
            let note = format!(
                "Weekly factor bar ({effective_factor_date}, Monday-snapped 1wk close) differs from daily MTM close ({pricing_d}); both effective dates are reported explicitly."
            );
            if !manifest.assumptions.iter().any(|a| a == &note) {
                manifest.assumptions.push(note);
            }
        }
    }
    manifest
}

async fn book_betas_as_of(
    deps: &ScenarioEngineDeps,
    book: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<(FittedBookModel, String)> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    // Always enforce an explicit exclusive upper bound (`eff + 1 day`) on weekly price, FX,
    // and factor fetches so live Monday/holiday open bars past `eff` can never leak into
    // fitted betas or stamp a future `effective_factor_date` (e.g. Dec 14 on a Dec 11 close).
    let yf_end_date = checked_next_day(eff)?;
    let yf_end = Some(yf_end_date);
    let is_backdated = eff < live_as_of;

    let market_tickers = book.market_tickers();
    let cache_key = {
        let mut raw = format!(
            "book_model|{}|{}|{:x}",
            eff.format("%Y-%m-%d"),
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha.to_bits(),
        );
        let mut sorted: Vec<(&String, &f64)> = book.holdings.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (tk, w) in sorted {
            raw.push_str(&format!("|{tk}={:.8}", w));
        }
        nami_core::hashing::sha256_hex_16(&raw)
    };
    if let Some(hit) = deps.single_flight.get_cached_book_model(&cache_key) {
        return Ok(hit);
    }

    let (prices_res, factors_res) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if is_backdated {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        yf_end_date,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history_for_date(
                        deps.config.beta_lookback_weeks,
                        eff,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
    );
    let prices = prices_res?;
    let (factor_returns, _history) = factors_res?;
    let local_returns = prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    // Derive `as_of` from the ACTUAL overlapping weekly observations `<= eff` used in the fit
    // (never blindly from an unconstrained `ticker_returns.dates.max()`).
    let factor_date_set: std::collections::HashSet<NaiveDate> = factor_returns
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff)
        .collect();
    let fallback_overlap_max = ticker_returns
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff && factor_date_set.contains(d))
        .max()
        .or_else(|| {
            factor_returns
                .dates
                .iter()
                .copied()
                .filter(|d| *d <= eff)
                .max()
        })
        .or_else(|| {
            ticker_returns
                .dates
                .iter()
                .copied()
                .filter(|d| *d <= eff)
                .max()
        });

    let book_owned = book.clone();
    let config_owned = deps.config.clone();
    let model = tokio::task::spawn_blocking(move || {
        fit_book_model_in_relative_basis(
            &book_owned,
            &config_owned,
            &factor_returns,
            &ticker_returns,
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Book betas task failed: {e}")))??;

    let fitted_max = model
        .residuals
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff)
        .max()
        .or(fallback_overlap_max)
        .ok_or_else(|| {
            NamiError::InsufficientHistory(
                "No weekly return dates available on or before effective market date.".to_string(),
            )
        })?;
    let as_of = fitted_max.format("%Y-%m-%d").to_string();

    deps.single_flight
        .put_cached_book_model(cache_key, model.clone(), as_of.clone());
    Ok((model, as_of))
}

/// LLM-free pre-scenario book profile: portfolio factor exposures (absolute-unit equivalent
/// of the relative-basis ridge model, so `E . s_abs == E_rel . s_rel` identically), per-name
/// fit quality sorted descending by `|weight|`, and weekly ±1σ empirical idio vol.
pub async fn compute_book_profile(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<BookProfileResponse> {
    compute_book_profile_as_of(deps, portfolio, None).await
}

pub async fn compute_book_profile_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<BookProfileResponse> {
    let (model, as_of) = book_betas_as_of(deps, portfolio, as_of_date).await?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let rel_exposures = model.betas_rel.portfolio_exposures(&portfolio.holdings);
    let factor_exposures = model.basis.exposures_to_absolute(&rel_exposures);
    let (idio_band_weekly, _, _) = portfolio_idio_band_empirical(
        Some(&model.residuals),
        &model.stats,
        &portfolio.holdings,
        1.0,
        MIN_REGRESSION_WEEKS,
    );

    let mut sorted_holdings: Vec<(&String, f64)> =
        portfolio.holdings.iter().map(|(t, &w)| (t, w)).collect();
    sorted_holdings.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));

    let per_name: Vec<BookProfileNameFit> = sorted_holdings
        .into_iter()
        .map(|(ticker, weight)| {
            let s = model.stats.get(ticker);
            BookProfileNameFit {
                ticker: ticker.clone(),
                weight,
                r2: s.map(|v| v.r2),
                r2_adj: s.and_then(|v| v.r2_adj),
                n_obs: s.map(|v| v.n_obs),
                idio_vol_weekly: s.map(|v| v.idio_vol_weekly),
            }
        })
        .collect();

    let run_manifest = build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        None,
        curated_as_of,
        &portfolio.holdings,
    );

    Ok(BookProfileResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        factor_exposures,
        per_name,
        idio_band_weekly,
        n_factors: model.betas_rel.factors.len(),
        run_manifest: Some(run_manifest),
    })
}

/// LLM-free all-events replay: pushes every registry event's realized factor
/// returns through the portfolio's relative-basis betas, sorted worst-first.
pub async fn compute_events_replay(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<EventsReplayResponse> {
    compute_events_replay_as_of(deps, portfolio, None).await
}

pub async fn compute_events_replay_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<EventsReplayResponse> {
    let live_as_of = latest_market_date();
    let effective_cutoff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            Some(resolve_effective_market_date(d, live_as_of))
        }
        None => None,
    };
    let (model_res, matrix_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
    );
    let (model, as_of) = model_res?;
    let matrix = matrix_res?;
    let events = load_events()?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let mut per_event = Vec::with_capacity(matrix.event_ids.len());
    for (idx, event_id) in matrix.event_ids.iter().enumerate() {
        let event = events.get(event_id).ok_or_else(|| {
            NamiError::Internal(format!("Event '{event_id}' missing from registry"))
        })?;
        // Point-in-time discipline: exclude events that ended after the requested historical date.
        if let Some(cutoff) = effective_cutoff {
            if event.end_date > cutoff {
                continue;
            }
        }
        let row_map = matrix.row_map(idx);
        let (replay_pnl, covered) =
            analog_replay_pnl_in_basis(portfolio, &model.betas_rel, &model.basis, &row_map);
        per_event.push(EventsReplayRow {
            event_id: event.id.clone(),
            name: event.name.clone(),
            start_date: event.start_date.format("%Y-%m-%d").to_string(),
            end_date: event.end_date.format("%Y-%m-%d").to_string(),
            window_calendar_days: (event.end_date - event.start_date).num_days(),
            tags: event.tags.clone(),
            replay_pnl,
            n_factors_covered: covered,
        });
    }
    per_event.sort_by(|a, b| a.replay_pnl.total_cmp(&b.replay_pnl));

    let run_manifest = build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &portfolio.holdings,
    );

    Ok(EventsReplayResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        n_factors: model.betas_rel.factors.len(),
        per_event,
        run_manifest: Some(run_manifest),
    })
}

/// Zero-LLM coherent scenario completion + Mahalanobis / Student-t(5) plausibility score.
/// Supports optional point-in-time `as_of_date` so backdated coherence checks use vintage
/// covariance and vintage betas with zero look-ahead leakage.
pub async fn compute_shock_completion(
    deps: &ScenarioEngineDeps,
    anchors: &IndexMap<String, f64>,
    horizon_weeks: f64,
    exposures: Option<&IndexMap<String, f64>>,
    portfolio: Option<&Portfolio>,
    as_of_date: Option<NaiveDate>,
) -> Result<ShockCompletionResponse> {
    let live_as_of = latest_market_date();
    let end_exclusive = match as_of_date.filter(|&d| d < live_as_of) {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            Some(checked_next_day(d)?)
        }
        None => None,
    };

    // On backdated vintages where pre-launch canonical factors (e.g. XLC before 2019)
    // were excluded from the vintage covariance matrix, drop those valid-but-unlaunched
    // keys while preserving unknown/typo keys so `complete_and_score_shocks` still fails closed.
    let filter_vintage_anchors =
        |cov: &nami_core::matrix::CovarianceMatrix| -> IndexMap<String, f64> {
            if end_exclusive.is_none() {
                return anchors.clone();
            }
            anchors
                .iter()
                .filter(|(k, _)| cov.index_of(k).is_some() || factor_by_name(k).is_none())
                .map(|(k, &v)| (k.clone(), v))
                .collect()
        };

    if exposures.is_none() {
        if let Some(book) = portfolio {
            let (cov_res, model_res) = tokio::join!(
                deps.warm_cache.get_factor_covariance_for_vintage(
                    deps.config.beta_lookback_weeks,
                    end_exclusive,
                    deps.market.as_ref(),
                    shrunk_covariance,
                ),
                book_betas_as_of(deps, book, as_of_date),
            );
            let (cov, delta) = cov_res?;
            let (model, _as_of) = model_res?;
            let rel_exp = model.betas_rel.portfolio_exposures(&book.holdings);
            let resolved_exposures = model.basis.exposures_to_absolute(&rel_exp);
            let vintage_anchors = filter_vintage_anchors(&cov);
            return complete_and_score_shocks(
                &vintage_anchors,
                &cov,
                delta,
                horizon_weeks,
                Some(&resolved_exposures),
            );
        }
    }

    let (cov, delta) = deps
        .warm_cache
        .get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            end_exclusive,
            deps.market.as_ref(),
            shrunk_covariance,
        )
        .await?;
    let vintage_anchors = filter_vintage_anchors(&cov);
    complete_and_score_shocks(&vintage_anchors, &cov, delta, horizon_weeks, exposures)
}

struct MacroTemplate {
    shocks: IndexMap<String, f64>,
    analog_ids: Vec<String>,
    summary: Option<String>,
}

fn extract_macro_template(cached_payload: &Value) -> Option<MacroTemplate> {
    let mut shocks = IndexMap::new();

    if let Some(raw_shocks) = cached_payload
        .get("factor_shocks")
        .and_then(Value::as_array)
    {
        for item in raw_shocks {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(factor) = obj.get("factor").and_then(Value::as_str) else {
                continue;
            };
            let Some(val) = obj.get("shock").and_then(Value::as_f64) else {
                continue;
            };
            if val.is_finite() && val.abs() > 1e-12 {
                shocks.insert(factor.to_string(), val);
            }
        }
    }
    if shocks.is_empty() {
        return None;
    }

    let mut analog_ids: Vec<String> = cached_payload
        .get("selected_event_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    if analog_ids.is_empty() {
        if let Some(arr) = cached_payload
            .get("analogs_selected")
            .and_then(Value::as_array)
        {
            analog_ids = arr
                .iter()
                .filter_map(|a| a.get("event_id").and_then(Value::as_str))
                .map(ToString::to_string)
                .collect();
        }
    }

    let summary = cached_payload
        .get("narrative")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.chars()
                .take(STRESS_PACK_SUMMARY_MAX_CHARS)
                .collect::<String>()
                .trim()
                .to_string()
        });

    Some(MacroTemplate {
        shocks,
        analog_ids,
        summary,
    })
}

async fn lookup_cached_sample_market_shocks(
    deps: &ScenarioEngineDeps,
    scenario_text: &str,
    effective_as_of: NaiveDate,
    samples: &IndexMap<String, Portfolio>,
) -> Option<MacroTemplate> {
    let mut candidate_keys = Vec::with_capacity(samples.len());
    for (sample_key, sample_book) in samples {
        if let Ok(ck) = compute_scenario_cache_key_for_effective_date(
            scenario_text,
            sample_key,
            &sample_book.holdings,
            &deps.config,
            effective_as_of,
            None,
            None,
            SupportedLanguage::En,
        ) {
            candidate_keys.push(ck);
        }
    }

    // Pass 1: sub-millisecond in-process hot LRU across all sample books.
    for ck in &candidate_keys {
        if let Some(hit) = deps.warm_cache.get_hot_scenario(ck) {
            if let Some(template) = extract_macro_template(&hit) {
                return Some(template);
            }
        }
    }

    // Pass 2: persistent scenario cache (msci_world checked first).
    let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
    for ck in &candidate_keys {
        if let Some(hit) = cached_json_or_miss(deps, ck, ttl_hours).await {
            if let Some(template) = extract_macro_template(&hit) {
                return Some(template);
            }
        }
    }

    None
}

async fn collect_stress_pack_specs(
    deps: &ScenarioEngineDeps,
    matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
    samples: &IndexMap<String, Portfolio>,
    live_as_of: NaiveDate,
) -> Vec<StressScenarioSpec> {
    let concurrency = STRESS_PACK_MAX_CONCURRENT_LOOKUPS
        .min(SAMPLE_SCENARIOS.len())
        .max(1);
    let sem = Arc::new(Semaphore::new(concurrency));
    let indexed_specs: Vec<(usize, StressScenarioSpec)> =
        join_all(SAMPLE_SCENARIOS.iter().enumerate().map(|(idx, sc)| {
            let sem = Arc::clone(&sem);
            async move {
                let _permit = sem.acquire_owned().await.ok();
                let spec =
                    match lookup_cached_sample_market_shocks(deps, sc.text, live_as_of, samples)
                        .await
                    {
                        Some(template) => StressScenarioSpec {
                            key: sc.key.to_string(),
                            name: sc.name.to_string(),
                            text: sc.text.to_string(),
                            source: "cached_macro_shocks".to_string(),
                            shocks: template.shocks,
                            analog_ids: template.analog_ids,
                            narrative_summary: template.summary,
                        },
                        None => {
                            let raw_tags = scenario_fallback_tags(sc.key);
                            let tags: &[&str] = if raw_tags.is_empty() {
                                &["volatility"]
                            } else {
                                raw_tags
                            };
                            let preferred_ids = scenario_fallback_events(sc.key);
                            let (emp_shocks, matched_ids) =
                                empirical_shocks_for_tags(matrix, events, tags, preferred_ids);
                            StressScenarioSpec {
                                key: sc.key.to_string(),
                                name: sc.name.to_string(),
                                text: sc.text.to_string(),
                                source: "historical_median".to_string(),
                                shocks: emp_shocks,
                                analog_ids: matched_ids,
                                narrative_summary: None,
                            }
                        }
                    };
                (idx, spec)
            }
        }))
        .await;

    let mut ordered = indexed_specs;
    ordered.sort_by_key(|(idx, _)| *idx);
    ordered.into_iter().map(|(_, s)| s).collect()
}

/// Zero-LLM 9-scenario Stress Pack for any portfolio (sample or custom).
///
/// Concurrently fetches portfolio betas, the full historical event matrix, and
/// optional benchmark betas; reuses today's cached macro shocks across the 4
/// sample books (stripping periphery shocks and truncating narratives to 240
/// chars), falling back transparently to empirical historical-analog medians.
pub async fn compute_stress_pack(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    benchmark: Option<&str>,
) -> Result<StressPackResponse> {
    compute_stress_pack_as_of(deps, portfolio, benchmark, None).await
}

pub async fn compute_stress_pack_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    benchmark: Option<&str>,
    as_of_date: Option<NaiveDate>,
) -> Result<StressPackResponse> {
    let benchmark_ticker = resolve_benchmark(portfolio, "custom", benchmark);
    let live_as_of = latest_market_date();
    let effective_date = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let is_backdated = effective_date < live_as_of;

    let (model_res, matrix_res, bench_betas) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
        async {
            let bt = benchmark_ticker.as_deref()?;
            if !is_backdated {
                if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
                    bt,
                    live_as_of,
                    deps.config.beta_lookback_weeks,
                    deps.config.ridge_alpha,
                ) {
                    return Some(cached);
                }
            }
            let mut h = IndexMap::new();
            h.insert(bt.to_string(), 1.0);
            let Ok(bench_portfolio) = Portfolio::new(bt, format!("Benchmark {bt}"), h, None) else {
                return None;
            };
            match book_betas_as_of(deps, &bench_portfolio, as_of_date).await {
                Ok((b_model, _as_of)) => {
                    if !is_backdated {
                        deps.warm_cache.remember_benchmark_betas(
                            bt,
                            live_as_of,
                            deps.config.beta_lookback_weeks,
                            deps.config.ridge_alpha,
                            b_model.betas_rel.clone(),
                        );
                    }
                    Some(b_model.betas_rel)
                }
                Err(err) => {
                    tracing::warn!("Stress-pack benchmark betas unavailable for {bt}: {err}");
                    None
                }
            }
        },
    );

    let (model, as_of) = model_res?;
    let matrix = matrix_res?;
    let events = load_events()?;
    let samples = sample_portfolios()?;
    let specs = collect_stress_pack_specs(deps, &matrix, events, samples, effective_date).await;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let mut resp = score_stress_pack_in_basis(
        portfolio,
        &model.betas_rel,
        Some(&model.basis),
        &specs,
        &as_of,
        benchmark_ticker.as_deref(),
        bench_betas.as_ref(),
    );
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Phase 63: Factor-Risk & Stress-Aware Portfolio Optimizer (Zero-LLM)
// ---------------------------------------------------------------------------

/// Input parameters for [`optimize_portfolio`].
#[derive(Debug, Clone)]
pub struct OptimizePortfolioEngineRequest {
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub benchmark: Option<String>,
    pub portfolio_nav: Option<f64>,
    pub as_of_date: Option<NaiveDate>,
    pub goal: OptimizationGoal,
    pub book_mode: OptimizationBookMode,
    pub candidate_tickers: Vec<String>,
    pub max_weight: Option<f64>,
    pub min_weight: Option<f64>,
    pub max_gross_exposure: Option<f64>,
    pub max_turnover: Option<f64>,
    pub min_position_weight: f64,
    pub transaction_cost_bps: f64,
    pub risk_aversion: Option<f64>,
    pub factor_bounds: IndexMap<String, OptimizerBound>,
    pub ticker_bounds: IndexMap<String, OptimizerBound>,
    pub locked_tickers: Vec<String>,
    pub excluded_tickers: Vec<String>,
    pub max_stress_loss: Option<f64>,
    pub stress_scenario_keys: Vec<String>,
    pub custom_stress_shocks: Option<IndexMap<String, f64>>,
    pub views: Vec<OptimizerView>,
    pub include_frontier: bool,
}

/// Zero-LLM enhanced risk analytics: Euler MCTR/CCTR, risk-vs-capital scatter, clustered
/// asset correlation matrix, historical/Student-t5 VaR & Expected Shortfall, concentration,
/// and cross-account overlap detection.
#[allow(clippy::too_many_arguments)]
pub async fn compute_book_risk_analytics(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    reporting_currency: &str,
    as_of_date: Option<NaiveDate>,
    valuation: Option<&PortfolioValuationResponse>,
    var_horizon_weeks: f64,
) -> Result<RiskAnalyticsResponse> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end = Some(checked_next_day(eff)?);

    let (model_res, cov_res, fr_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
    );
    let (model, as_of) = model_res?;
    let (cov_1w, _delta) = cov_res?;
    let factor_returns_opt = fr_res.ok().map(|(fr, hist)| hist.unwrap_or(fr));
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let scope_label = portfolio.name.clone();
    let rep_ccy = reporting_currency.to_string();
    let holdings = portfolio.holdings.clone();
    let val_owned = valuation.cloned();
    let as_of_for_manifest = as_of.clone();

    let mut resp = tokio::task::spawn_blocking(move || {
        compute_risk_analytics(&RiskAnalyticsInput {
            scope_label: &scope_label,
            reporting_currency: &rep_ccy,
            as_of_date: &as_of,
            holdings: &holdings,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w_abs: &cov_1w,
            stats: &model.stats,
            factor_returns_weekly: factor_returns_opt.as_ref(),
            valuation: val_owned.as_ref(),
            var_horizon_weeks,
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Risk analytics task failed: {e}")))??;
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of_for_manifest,
        valuation.and_then(|v| v.run_manifest.as_ref()),
        reporting_currency,
        None,
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

/// Evaluated deterministic factor-shock outcome for interactive branching / replay (Phase 73).
/// Reuses the exact `ridge-rel-v4` factor regression + `portfolio_pnl_direct_relative` /
/// `portfolio_pnl_completed` engine with zero second pricing model.
#[derive(Debug, Clone)]
pub struct EvaluatedShockOutcome {
    pub pnl: nami_core::schemas::PortfolioPnL,
    pub completed_shocks: IndexMap<String, f64>,
    pub factor_date: String,
    pub ticker_betas_rel: IndexMap<String, IndexMap<String, f64>>,
    pub shrinkage_delta: f64,
}

/// Evaluate an explicit native-unit factor-shock vector (either keeping unspecified shocks fixed
/// via `portfolio_pnl_direct_relative`, or completing unspecified shocks conditionally via
/// `portfolio_pnl_completed`) on a pinned portfolio at `as_of_date`.
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_shocks_for_portfolio(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    explicit_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    complete_unspecified: bool,
    horizon_weeks: f64,
    as_of_date: Option<NaiveDate>,
) -> Result<EvaluatedShockOutcome> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end_date = checked_next_day(eff)?;
    let yf_end = Some(yf_end_date);
    let is_backdated = eff < live_as_of;
    let (model_res, cov_res, fr_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            if is_backdated { yf_end } else { None },
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        async {
            if is_backdated {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        yf_end_date,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history_for_date(
                        deps.config.beta_lookback_weeks,
                        eff,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
    );
    let (model, factor_date) = model_res?;
    let (cov_1w, shrinkage_delta) = match cov_res {
        Ok((c, d)) => (Some(c), d),
        Err(_) => (None, 0.0),
    };
    let factor_returns_opt = fr_res.ok().map(|(fr, hist)| hist.unwrap_or(fr));

    let completed = if complete_unspecified {
        let Some(ref cov) = cov_1w else {
            return Err(NamiError::Unavailable(
                "Factor covariance unavailable for conditional shock completion.".to_string(),
            ));
        };
        nami_math::shocks::portfolio_pnl_completed(
            portfolio,
            &model.betas_rel,
            &model.basis,
            explicit_shocks,
            periphery_shocks,
            factor_returns_opt.as_ref(),
            cov,
            shrinkage_delta,
            horizon_weeks.max(1.0),
        )?
    } else {
        nami_math::shocks::portfolio_pnl_direct_relative(
            portfolio,
            &model.betas_rel,
            &model.basis,
            explicit_shocks,
            periphery_shocks,
            factor_returns_opt.as_ref(),
            cov_1w.as_ref(),
            shrinkage_delta,
            horizon_weeks.max(1.0),
        )?
    };

    let mut ticker_betas_rel = IndexMap::new();
    for (ti, tk) in model.betas_rel.tickers.iter().enumerate() {
        let mut row = IndexMap::new();
        for (fi, fac) in model.betas_rel.factors.iter().enumerate() {
            let b = model.betas_rel.rows[ti][fi];
            if b.abs() > 1e-6 {
                row.insert(fac.clone(), b);
            }
        }
        ticker_betas_rel.insert(tk.clone(), row);
    }

    Ok(EvaluatedShockOutcome {
        pnl: completed.pnl,
        completed_shocks: completed
            .completion
            .map(|c| c.completed_shocks)
            .unwrap_or_else(|| explicit_shocks.clone()),
        factor_date,
        ticker_betas_rel,
        shrinkage_delta,
    })
}

/// Exact two-factor sensitivity grid evaluation: fits `book_betas_as_of` ONCE and reprices
/// EVERY `(x_val, y_val)` cell in memory via `portfolio_pnl_direct_relative` (zero network
/// calls inside the grid loop, bounded <= 7×7 = 49 cells).
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_two_factor_grid_for_portfolio(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    base_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    x_factor: &str,
    x_values_native: &[f64],
    y_factor: &str,
    y_values_native: &[f64],
    horizon_weeks: f64,
    as_of_date: Option<NaiveDate>,
) -> Result<(
    String,
    Vec<(usize, usize, nami_core::schemas::PortfolioPnL)>,
)> {
    if x_values_native.is_empty()
        || y_values_native.is_empty()
        || x_values_native.len() > 7
        || y_values_native.len() > 7
    {
        return Err(NamiError::Validation(
            "Sensitivity heatmap axes must each have between 1 and 7 steps (max 7x7 = 49 cells)."
                .to_string(),
        ));
    }
    let (model, factor_date) = book_betas_as_of(deps, portfolio, as_of_date).await?;
    let mut results = Vec::with_capacity(x_values_native.len() * y_values_native.len());
    for (ri, &yv) in y_values_native.iter().enumerate() {
        for (ci, &xv) in x_values_native.iter().enumerate() {
            let mut shocks = base_shocks.clone();
            shocks.insert(x_factor.to_string(), xv);
            shocks.insert(y_factor.to_string(), yv);
            let res = nami_math::shocks::portfolio_pnl_direct_relative(
                portfolio,
                &model.betas_rel,
                &model.basis,
                &shocks,
                periphery_shocks,
                None,
                None,
                0.0,
                horizon_weeks.max(1.0),
            )?;
            results.push((ri, ci, res.pnl));
        }
    }
    Ok((factor_date, results))
}

/// Zero-LLM closed-form minimum-Mahalanobis reverse stress test.
#[allow(clippy::too_many_arguments)]
pub async fn compute_book_reverse_stress(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    reporting_currency: &str,
    nav_reporting: Option<f64>,
    liquid_assets_reporting: Option<f64>,
    target_loss_pct: Option<f64>,
    target_loss_reporting: Option<f64>,
    horizon_weeks: f64,
    allowed_factors: &[String],
    as_of_date: Option<NaiveDate>,
) -> Result<ReverseStressResponse> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end = Some(checked_next_day(eff)?);

    let (model_res, cov_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
    );
    let (model, as_of) = model_res?;
    let (cov_1w, _delta) = cov_res?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let rel_exp = model.betas_rel.portfolio_exposures(&portfolio.holdings);
    let abs_exp = model.basis.exposures_to_absolute(&rel_exp);

    let mut resp = compute_reverse_stress(
        &portfolio.name,
        reporting_currency,
        nav_reporting,
        liquid_assets_reporting,
        &abs_exp,
        &cov_1w,
        target_loss_pct,
        target_loss_reporting,
        horizon_weeks,
        allowed_factors,
    )?;
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        reporting_currency,
        None,
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

/// Zero-LLM factor-risk & stress-aware portfolio optimizer orchestrator.
///
/// Concurrently fits `ridge-rel-v4` betas on the union of current holdings and
/// candidate hedge sleeves, loads the Ledoit–Wolf factor covariance + 9 Stress Pack
/// scenarios + optional benchmark betas, and runs [`optimize_portfolio_math_extended`]
/// off the async runtime via `spawn_blocking`.
pub async fn optimize_portfolio(
    deps: &ScenarioEngineDeps,
    req: &OptimizePortfolioEngineRequest,
    progress: &dyn ProgressSink,
) -> Result<PortfolioOptimizeResponse> {
    optimize_portfolio_extended(deps, req, &[], None, progress).await
}

pub async fn optimize_portfolio_extended(
    deps: &ScenarioEngineDeps,
    req: &OptimizePortfolioEngineRequest,
    extra_group_bounds: &[GroupWeightBound],
    executable_input: Option<ExecutablePlanInput>,
    progress: &dyn ProgressSink,
) -> Result<PortfolioOptimizeResponse> {
    let live_as_of = latest_market_date();
    let effective_as_of = match req.as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let is_backdated = effective_as_of < live_as_of;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };
    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());

    // Build deduplicated ordered universe: starting holdings + candidate hedges.
    let mut universe_tickers: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current_holdings: IndexMap<String, f64> = IndexMap::new();
    for (ticker, &w) in &req.portfolio.holdings {
        let up = ticker.trim().to_ascii_uppercase();
        if seen.insert(up.clone()) {
            universe_tickers.push(up.clone());
        }
        *current_holdings.entry(up).or_insert(0.0) += w;
    }

    let mut candidate_set: HashSet<String> = HashSet::new();
    for raw in &req.candidate_tickers {
        let up = raw.trim().to_ascii_uppercase();
        if nami_core::portfolio::validate_ticker_symbol(&up).is_err() {
            return Err(NamiError::Validation(format!(
                "Invalid candidate ticker '{raw}'."
            )));
        }
        if seen.insert(up.clone()) {
            universe_tickers.push(up.clone());
            candidate_set.insert(up);
        }
    }

    if universe_tickers.len() > MAX_PORTFOLIO_POSITIONS {
        return Err(NamiError::Validation(format!(
            "Combined holdings + candidates ({}) exceeds maximum of {MAX_PORTFOLIO_POSITIONS} positions.",
            universe_tickers.len()
        )));
    }

    let fit_portfolio = build_universe_fitting_portfolio(
        &req.portfolio.name,
        &universe_tickers,
        benchmark_ticker.clone(),
    )?;

    let bench_in_universe = benchmark_ticker
        .as_deref()
        .is_some_and(|bt| universe_tickers.iter().any(|t| t.eq_ignore_ascii_case(bt)));

    progress.stage("market", "start");
    let (model_res, cov_res, matrix_res, bench_res) = tokio::join!(
        book_betas_as_of(deps, &fit_portfolio, req.as_of_date),
        async {
            let (cov, _delta) = deps
                .warm_cache
                .get_factor_covariance_for_vintage(
                    deps.config.beta_lookback_weeks,
                    yf_end,
                    deps.market.as_ref(),
                    shrunk_covariance,
                )
                .await?;
            Ok::<_, NamiError>(cov)
        },
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
        async {
            if bench_in_universe {
                return None;
            }
            let bt = benchmark_ticker.as_deref()?;
            if !is_backdated {
                if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
                    bt,
                    live_as_of,
                    deps.config.beta_lookback_weeks,
                    deps.config.ridge_alpha,
                ) {
                    return Some((cached, None));
                }
            }
            let mut h = IndexMap::new();
            h.insert(bt.to_string(), 1.0);
            let Ok(bench_portfolio) = Portfolio::new(bt, format!("Benchmark {bt}"), h, None) else {
                return None;
            };
            match book_betas_as_of(deps, &bench_portfolio, req.as_of_date).await {
                Ok((b_model, _)) => {
                    if !is_backdated {
                        deps.warm_cache.remember_benchmark_betas(
                            bt,
                            live_as_of,
                            deps.config.beta_lookback_weeks,
                            deps.config.ridge_alpha,
                            b_model.betas_rel.clone(),
                        );
                    }
                    let idio = b_model.stats.get(bt).map(|s| s.idio_vol_weekly);
                    Some((b_model.betas_rel, idio))
                }
                Err(err) => {
                    tracing::warn!("Optimizer benchmark betas unavailable for {bt}: {err}");
                    None
                }
            }
        },
    );
    progress.stage("market", "done");

    let (model, as_of) = model_res?;
    let cov_1w_abs = cov_res?;
    let matrix = matrix_res?;

    progress.stage("stress_pack", "start");
    let events = load_events()?;
    let samples = sample_portfolios()?;
    let specs = collect_stress_pack_specs(deps, &matrix, events, samples, effective_as_of).await;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let mut scenarios = scenario_inputs_from_stress_pack(&specs, &req.stress_scenario_keys);
    if let Some(ref custom_shocks) = req.custom_stress_shocks {
        if !custom_shocks.is_empty() {
            let mut cleaned = IndexMap::new();
            for (k, &v) in custom_shocks {
                if v.is_finite() {
                    cleaned.insert(k.trim().to_ascii_uppercase(), v);
                }
            }
            if !cleaned.is_empty() {
                scenarios.push(OptimizerScenarioInput {
                    key: "custom_stress".to_string(),
                    name: "Custom stress shock".to_string(),
                    shocks_abs: cleaned,
                    is_custom: true,
                    include_in_objective: true,
                    include_in_comparison: true,
                });
            }
        }
    }
    progress.stage("stress_pack", "done");

    progress.stage("optimize", "start");
    let portfolio_name = req.portfolio.name.clone();
    let goal = req.goal;
    let book_mode = req.book_mode;
    let max_weight = req.max_weight;
    let min_weight = req.min_weight;
    let max_gross_exposure = req.max_gross_exposure;
    let max_turnover = req.max_turnover;
    let min_position_weight = req.min_position_weight;
    let transaction_cost_bps = req.transaction_cost_bps;
    let risk_aversion = req.risk_aversion;
    let factor_bounds = req.factor_bounds.clone();
    let ticker_bounds = req.ticker_bounds.clone();
    let locked_tickers = req.locked_tickers.clone();
    let excluded_tickers = req.excluded_tickers.clone();
    let max_stress_loss = req.max_stress_loss;
    let views = req.views.clone();
    let include_frontier = req.include_frontier;
    let portfolio_nav = req.portfolio_nav;
    let extra_bounds_owned = extra_group_bounds.to_vec();

    let as_of_for_manifest = as_of.clone();
    let holdings_for_manifest = current_holdings.clone();
    let mut response = tokio::task::spawn_blocking(move || {
        optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: &portfolio_name,
                as_of: &as_of,
                current_holdings: &current_holdings,
                universe_tickers: &universe_tickers,
                candidate_tickers: &candidate_set,
                betas_rel: &model.betas_rel,
                basis: &model.basis,
                cov_1w_abs: &cov_1w_abs,
                stats: &model.stats,
                benchmark_ticker: benchmark_ticker.as_deref(),
                benchmark_betas_rel: bench_res.as_ref().map(|(b, _)| b),
                benchmark_idio_weekly: bench_res.as_ref().and_then(|(_, idio)| *idio),
                portfolio_nav,
                scenarios: &scenarios,
                goal,
                book_mode,
                max_weight,
                min_weight,
                max_gross_exposure,
                max_turnover,
                min_position_weight,
                transaction_cost_bps,
                risk_aversion,
                factor_bounds: &factor_bounds,
                ticker_bounds: &ticker_bounds,
                locked_tickers: &locked_tickers,
                excluded_tickers: &excluded_tickers,
                max_stress_loss,
                views: &views,
                include_frontier,
            },
            &extra_bounds_owned,
            executable_input.as_ref(),
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Portfolio optimization task failed: {e}")))??;

    response.run_manifest = Some(build_engine_run_manifest(
        req.as_of_date,
        &as_of_for_manifest,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &holdings_for_manifest,
    ));

    progress.stage("optimize", "done");
    Ok(response)
}

// ---------------------------------------------------------------------------
// Phase 59: Multi-Horizon Macro Stress & Trajectory Pipelines
// ---------------------------------------------------------------------------

/// Input parameters for [`run_horizon_scenario`].
#[derive(Debug, Clone)]
pub struct RunHorizonScenarioRequest {
    pub scenario_text: String,
    pub horizons: Vec<(String, f64)>,
    pub weight_mode: HorizonWeightMode,
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub market_date: Option<NaiveDate>,
    pub benchmark: Option<String>,
    pub language: SupportedLanguage,
    pub skip_cache: bool,
}

/// Default tactical horizon grid (`1W`, `1M`, `3M`, `6M`, `1Y` in exact integer weeks).
pub fn default_tactical_horizons() -> Vec<(String, f64)> {
    vec![
        ("1W".to_string(), 1.0),
        ("1M".to_string(), 4.0),
        ("3M".to_string(), 13.0),
        ("6M".to_string(), 26.0),
        ("1Y".to_string(), 52.0),
    ]
}

/// Deterministic cache key for LLM multi-horizon macro scenario runs.
#[allow(clippy::too_many_arguments)]
pub fn compute_horizon_cache_key(
    scenario_text: &str,
    portfolio_key: &str,
    portfolio_holdings: &IndexMap<String, f64>,
    horizons: &[(String, f64)],
    weight_mode: HorizonWeightMode,
    config: &Config,
    market_date: Option<NaiveDate>,
    benchmark_ticker: Option<&str>,
    language: SupportedLanguage,
) -> String {
    let today = latest_market_date();
    let effective_as_of = resolve_effective_market_date(market_date.unwrap_or(today), today);
    let holdings_bt: BTreeMap<String, f64> = portfolio_holdings
        .iter()
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    let rspec = default_regression_spec(config.beta_lookback_weeks, config.ridge_alpha);
    horizon_scenario_cache_key(&HorizonCacheKeyInput {
        scenario_text,
        portfolio_key,
        portfolio_holdings: &holdings_bt,
        horizons,
        weight_mode: weight_mode.as_str(),
        market_date: effective_as_of,
        model_id: &config.vertex_model_id,
        horizon_prompt_version: HORIZON_PROMPT_VERSION,
        factor_universe_version: factor_universe_version(),
        regression_spec: &rspec,
        benchmark_ticker,
        structured_thinking_level: config.structured_thinking_level.as_deref(),
        language: language.as_str(),
    })
}

async fn fit_benchmark_betas_for_horizon(
    deps: &ScenarioEngineDeps,
    benchmark_ticker: Option<&str>,
    as_of: NaiveDate,
    is_backdated: bool,
    yf_end: Option<NaiveDate>,
    factor_returns: &TimeSeriesMatrix,
    basis: &RelativeBasis,
) -> Option<BetaMatrix> {
    let bt = benchmark_ticker?;
    if !is_backdated {
        if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
            bt,
            as_of,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
        ) {
            return Some(cached);
        }
    }
    let bench_prices = deps
        .market
        .fetch_weekly_prices(
            &[bt.to_string()],
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        )
        .await
        .ok()?;
    let local_bench = bench_prices.pct_change_weekly();
    let bench_returns = convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
        .await
        .ok()?;
    let mut h = IndexMap::new();
    h.insert(bt.to_string(), 1.0);
    let bench_portfolio = Portfolio::new(bt, "Benchmark", h, None).ok()?;
    let factor_returns_rel = basis.transform_returns(factor_returns);
    let (betas, _, _) = estimate_betas_cash_aware(
        &bench_portfolio,
        &deps.config,
        &factor_returns_rel,
        &bench_returns,
    )
    .ok()?;
    if !is_backdated {
        deps.warm_cache.remember_benchmark_betas(
            bt,
            as_of,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
            betas.clone(),
        );
    }
    Some(betas)
}

/// Zero-LLM multi-horizon macro completion, dual plausibility, compounded path pricing, and
/// `1e-12`-reconciled Conditional Shapley attribution (used by Sandbox & Merged Scenarios).
#[allow(clippy::too_many_arguments)]
pub async fn compute_horizon_path_free(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    portfolio_key: &str,
    checkpoints: &[HorizonCheckpointInput],
    weight_mode: HorizonWeightMode,
    benchmark: Option<&str>,
    as_of_date: Option<NaiveDate>,
    source_mode: &str,
    narrative: &str,
    macro_assumptions: &[String],
) -> Result<HorizonPathResponse> {
    let live_as_of = latest_market_date();
    if let Some(req_d) = as_of_date {
        nami_core::calendar::validate_market_date(req_d, live_as_of)?;
    }
    let effective_as_of =
        resolve_effective_market_date(as_of_date.unwrap_or(live_as_of), live_as_of);
    let is_backdated = effective_as_of < live_as_of;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };
    let benchmark_ticker = resolve_benchmark(portfolio, portfolio_key, benchmark);
    let market_tickers = portfolio.market_tickers();

    let (prices_res, factors_res, cov_res, full_curated) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        deps.warm_cache.get_curated_full_factor_returns(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;
    if is_backdated {
        apply_vintage_factor_filter(&mut factor_returns, &mut factor_history, None);
    }
    let (cov_1w, shrinkage_delta) = cov_res?;

    let local_returns = ticker_prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    let book_owned = portfolio.clone();
    let config_owned = deps.config.clone();
    let fr_for_fit = factor_returns.clone();
    let model = tokio::task::spawn_blocking(move || {
        fit_book_model_in_relative_basis(&book_owned, &config_owned, &fr_for_fit, &ticker_returns)
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon beta fit failed: {e}")))??;

    let bench_betas = fit_benchmark_betas_for_horizon(
        deps,
        benchmark_ticker.as_deref(),
        effective_as_of,
        is_backdated,
        yf_end,
        &factor_returns,
        &model.basis,
    )
    .await;

    let rolling_source = full_curated.unwrap_or_else(|| factor_returns.clone());
    let portfolio_owned = portfolio.clone();
    let portfolio_key_owned = portfolio_key.to_string();
    let checkpoints_owned = checkpoints.to_vec();
    let source_mode_owned = source_mode.to_string();
    let narrative_owned = narrative.to_string();
    let macro_assumptions_owned = macro_assumptions.to_vec();

    tokio::task::spawn_blocking(move || {
        compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio_owned,
            portfolio_key: &portfolio_key_owned,
            as_of: effective_as_of,
            checkpoints: &checkpoints_owned,
            weight_mode,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w: &cov_1w,
            shrinkage_delta,
            factor_history_abs: factor_history.as_ref(),
            residuals: Some(&model.residuals),
            stats: &model.stats,
            rolling_history_returns: Some(&rolling_source),
            benchmark_ticker: benchmark_ticker.as_deref(),
            benchmark_betas_rel: bench_betas.as_ref(),
            scenario_text: "",
            narrative: &narrative_owned,
            macro_assumptions: &macro_assumptions_owned,
            citations: &[],
            source_mode: &source_mode_owned,
            language: SupportedLanguage::En,
            cache_key: None,
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon path computation failed: {e}")))?
}

/// One-shot LLM Macro-First Multi-Horizon scenario orchestrator:
/// cache check -> parallel market + FRED + MOF JGB + rolling-H envelopes + overlapped betas
/// -> two-call grounded narrative + structured multi-horizon macro proposal -> deterministic
/// horizon completion, dual plausibility, compounded path pricing, and Conditional Shapley.
pub async fn run_horizon_scenario(
    deps: &ScenarioEngineDeps,
    model: &GeminiService,
    req: &RunHorizonScenarioRequest,
    progress: &dyn ProgressSink,
) -> Result<HorizonPathResponse> {
    let horizons = if req.horizons.is_empty() {
        default_tactical_horizons()
    } else {
        req.horizons.clone()
    };
    if horizons.is_empty() || horizons.len() > nami_math::MAX_HORIZON_CHECKPOINTS {
        return Err(NamiError::Validation(format!(
            "Horizons must contain 1 to {} checkpoints; got {}",
            nami_math::MAX_HORIZON_CHECKPOINTS,
            horizons.len()
        )));
    }
    let mut prev_h = 0.0_f64;
    for (label, w) in &horizons {
        if label.trim().is_empty()
            || !w.is_finite()
            || *w <= prev_h
            || *w > nami_math::MAX_HORIZON_WEEKS
        {
            return Err(NamiError::Validation(format!(
                "Invalid horizon slot ('{label}', {w}): must be strictly increasing in (0, {}]",
                nami_math::MAX_HORIZON_WEEKS
            )));
        }
        prev_h = *w;
    }

    let today = latest_market_date();
    if let Some(req_d) = req.market_date {
        nami_core::calendar::validate_market_date(req_d, today)?;
    }
    let effective_as_of = resolve_effective_market_date(req.market_date.unwrap_or(today), today);
    let is_backdated = effective_as_of < today;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());
    let cache_key = compute_horizon_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &horizons,
        req.weight_mode,
        &deps.config,
        req.market_date,
        benchmark_ticker.as_deref(),
        req.language,
    );
    let _flight = deps.single_flight.acquire(&cache_key).await;

    let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
    progress.stage("cache_check", "start");
    if !req.skip_cache {
        if let Some(hit) = deps.warm_cache.get_hot_scenario(&cache_key) {
            if let Ok(mut cached_resp) = serde_json::from_value::<HorizonPathResponse>(hit) {
                cached_resp.cache_key = Some(cache_key.clone());
                progress.cache_hit(true);
                progress.stage("cache_hit", "done");
                return Ok(cached_resp);
            }
        }
        if let Some(hit) = cached_json_or_miss(deps, &cache_key, ttl_hours).await {
            if let Ok(mut cached_resp) = serde_json::from_value::<HorizonPathResponse>(hit.clone())
            {
                deps.warm_cache.put_hot_scenario(cache_key.clone(), hit);
                cached_resp.cache_key = Some(cache_key.clone());
                progress.cache_hit(true);
                progress.stage("cache_hit", "done");
                return Ok(cached_resp);
            }
        }
    }
    progress.cache_hit(false);
    progress.stage("cache_check", "done");

    // 1. Concurrent market + macro curves + full history fetches.
    progress.stage("market", "start");
    let market_tickers = req.portfolio.market_tickers();
    let (prices_res, factors_res, cov_res, regime_prices, fred_curves, jgb_curves, full_curated) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        async {
            if is_backdated {
                fetch_regime_indicators(yf_end, REGIME_LOOKBACK_WEEKS, deps.market.as_ref()).await
            } else {
                deps.warm_cache
                    .get_regime_indicators(REGIME_LOOKBACK_WEEKS, deps.market.as_ref())
                    .await
            }
        },
        deps.warm_cache.get_fred_macro_curves(),
        deps.warm_cache.get_jgb_macro_curves(),
        deps.warm_cache.get_curated_full_factor_returns(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;
    let (cov_1w, shrinkage_delta) = cov_res?;

    let mut factor_universe_desc = factor_prompt_descriptions(None);
    if is_backdated {
        apply_vintage_factor_filter(
            &mut factor_returns,
            &mut factor_history,
            Some(&mut factor_universe_desc),
        );
    }

    let market_context = merge_jgb_macro_context(
        build_market_regime_context(
            effective_as_of,
            Some(&factor_returns),
            Some(&ticker_prices),
            Some(&req.portfolio.holdings),
            regime_prices.as_ref(),
            fred_curves.as_ref(),
        ),
        jgb_curves.as_ref(),
        effective_as_of,
    );
    progress.stage("market", "done");

    // 2. Vintage rolling-H empirical envelopes + overlapped portfolio/benchmark beta prep.
    progress.stage("envelope", "start");
    let rolling_source = full_curated.unwrap_or_else(|| factor_returns.clone());
    let mut envelopes_by_label: IndexMap<String, Vec<RollingEnvelopeRow>> = IndexMap::new();
    for (label, weeks) in &horizons {
        let rows = compute_rolling_horizon_envelope(&rolling_source, *weeks, Some(effective_as_of));
        if !rows.is_empty() {
            envelopes_by_label.insert(label.clone(), rows);
        }
    }
    progress.stage("envelope", "done");

    let prep_portfolio = req.portfolio.clone();
    let prep_config = deps.config.clone();
    let prep_market = Arc::clone(&deps.market);
    let prep_fr = factor_returns.clone();
    let prep_hist = factor_history.clone();
    let betas_handle: AbortOnDrop<Result<FittedBookModel>> =
        AbortOnDrop::new(tokio::spawn(async move {
            let local_returns = ticker_prices.pct_change_weekly();
            let t_returns =
                convert_weekly_returns_to_usd(&local_returns, prep_market.as_ref(), yf_end).await?;
            tokio::task::spawn_blocking(move || {
                let model = fit_book_model_in_relative_basis(
                    &prep_portfolio,
                    &prep_config,
                    &prep_fr,
                    &t_returns,
                )?;
                if let Some(ref hist) = prep_hist {
                    let rel_hist = model.basis.transform_returns(hist);
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        warm_full_conditional_explainer(
                            &model.betas_rel,
                            &prep_portfolio.holdings,
                            &rel_hist,
                            DEFAULT_MIN_BACKGROUND_ROWS,
                        );
                    }));
                }
                Ok(model)
            })
            .await
            .map_err(|e| NamiError::Internal(format!("Horizon beta prep failed: {e}")))?
        }));

    // 3. Two-step grounded narrative + multi-horizon macro anchor proposal.
    progress.stage("narrative", "start");
    let allowed_factors: IndexMap<String, usize> = cov_1w
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.clone(), i))
        .collect();
    let propose_req = ProposeHorizonShocksRequest {
        scenario_text: &req.scenario_text,
        portfolio: &req.portfolio,
        horizons: &horizons,
        factor_universe_descriptions: &factor_universe_desc,
        rolling_envelopes: &envelopes_by_label,
        is_backdated,
        as_of_date: effective_as_of,
        market_context: market_context.as_ref(),
        language: req.language.as_str(),
    };
    let (proposal, citations) = model
        .propose_horizon_shocks_with_retry(
            &propose_req,
            |out| {
                validate_horizon_proposal(
                    out,
                    &horizons,
                    &envelopes_by_label,
                    &req.portfolio,
                    &allowed_factors,
                )
            },
            1,
        )
        .await?;
    progress.stage("narrative", "done");

    // 4. Join betas + fit benchmark + compute full multi-horizon trajectory.
    progress.stage("betas", "start");
    let model = betas_handle
        .join()
        .await
        .map_err(|e| NamiError::Internal(format!("Horizon beta join failed: {e}")))??;
    let bench_betas = fit_benchmark_betas_for_horizon(
        deps,
        benchmark_ticker.as_deref(),
        effective_as_of,
        is_backdated,
        yf_end,
        &factor_returns,
        &model.basis,
    )
    .await;
    progress.stage("betas", "done");

    progress.stage("attribution", "start");
    let checkpoint_inputs: Vec<HorizonCheckpointInput> = proposal
        .checkpoints
        .iter()
        .zip(horizons.iter())
        .map(|(cp, (exp_label, exp_weeks))| {
            let macro_anchors: IndexMap<String, f64> = cp
                .macro_anchors
                .iter()
                .filter(|fs| allowed_factors.contains_key(&fs.factor))
                .map(|fs| (fs.factor.clone(), fs.shock))
                .collect();
            let overrides: IndexMap<String, f64> = cp
                .overrides
                .iter()
                .filter(|fs| allowed_factors.contains_key(&fs.factor))
                .map(|fs| (fs.factor.clone(), fs.shock))
                .collect();
            let periphery_shocks: IndexMap<String, f64> = cp
                .periphery_shocks
                .iter()
                .filter(|ps| {
                    ps.ticker != CASH_TICKER && req.portfolio.holdings.contains_key(&ps.ticker)
                })
                .map(|ps| (ps.ticker.clone(), ps.shock))
                .collect();
            HorizonCheckpointInput {
                label: exp_label.clone(),
                horizon_weeks: *exp_weeks,
                macro_anchors,
                overrides,
                periphery_shocks,
                narrative_note: Some(cp.narrative_note.clone()),
            }
        })
        .collect();

    let portfolio_owned = req.portfolio.clone();
    let portfolio_key_owned = req.portfolio_key.clone();
    let scenario_text_owned = req.scenario_text.clone();
    let narrative_owned = proposal.narrative.clone();
    let macro_assumptions_owned = proposal.macro_assumptions.clone();
    let citations_owned = citations.clone();
    let language = req.language;
    let weight_mode = req.weight_mode;
    let cache_key_owned = cache_key.clone();

    let response = tokio::task::spawn_blocking(move || {
        compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio_owned,
            portfolio_key: &portfolio_key_owned,
            as_of: effective_as_of,
            checkpoints: &checkpoint_inputs,
            weight_mode,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w: &cov_1w,
            shrinkage_delta,
            factor_history_abs: factor_history.as_ref(),
            residuals: Some(&model.residuals),
            stats: &model.stats,
            rolling_history_returns: Some(&rolling_source),
            benchmark_ticker: benchmark_ticker.as_deref(),
            benchmark_betas_rel: bench_betas.as_ref(),
            scenario_text: &scenario_text_owned,
            narrative: &narrative_owned,
            macro_assumptions: &macro_assumptions_owned,
            citations: &citations_owned,
            source_mode: "llm",
            language,
            cache_key: Some(cache_key_owned),
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon attribution failed: {e}")))??;
    progress.stage("attribution", "done");

    if let Ok(val) = serde_json::to_value(&response) {
        deps.warm_cache
            .put_hot_scenario(cache_key.clone(), val.clone());
        if let Err(err) = deps.scenario_cache.put_json(&cache_key, &val).await {
            tracing::warn!(
                cache_key = %cache_key,
                error = %err,
                "Failed to persist horizon scenario cache entry"
            );
        }
    }

    Ok(response)
}

// ---------------------------------------------------------------------------
// Tests & reusable mock harness (shared with `narrative_shapley.rs` tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::json;

    use nami_core::traits::{
        GeminiTransport, GenerateContentRequest, GenerateContentResponse, GroundingWebChunk,
        UsageTokens,
    };
    use nami_core::universe::{factor_unit_for_column, FactorReturnUnit};
    use nami_data::InMemoryCache;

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

            let idio_state = Self::ticker_seed(ticker)
                .wrapping_add((step as u64).wrapping_mul(0xBF58476D1CE4E5B9));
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
            F: Fn(&GenerateContentRequest) -> Result<GenerateContentResponse>
                + Send
                + Sync
                + 'static,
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
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration as StdDuration;

    use nami_core::portfolio::get_sample_portfolio;
    use nami_core::traits::{GenerateContentResponse, GroundingWebChunk, NoopProgress};
    use nami_data::InMemoryCache;
    use serde_json::json;
    use tokio::sync::Barrier;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn base_req(portfolio: Portfolio, portfolio_key: &str) -> RunScenarioRequest {
        RunScenarioRequest {
            scenario_text: "Broad tech valuation reset and credit squeeze".to_string(),
            portfolio,
            portfolio_key: portfolio_key.to_string(),
            market_date: None,
            position_quantities: None,
            portfolio_nav: None,
            reporting_currency: None,
            benchmark: None,
            pinned_event_ids: None,
            language: SupportedLanguage::En,
            skip_cache: false,
        }
    }

    #[tokio::test]
    async fn live_cache_miss_then_hit_with_hot_lru_and_benchmark_overlay() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(ConfigurableCache::new(true));
        let deps = make_deps(market, cache.clone());

        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
                "svb-banking-2023".to_string(),
            ],
            vec![("SPY", -0.14), ("XLK", -0.19), ("VIX", 0.55)],
        ));
        let gemini = GeminiService::new(transport.clone(), &deps.config);
        let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");

        // Miss run
        let p1 = RecordingProgress::default();
        let res1 = run_scenario(&deps, &gemini, &req, &p1).await.unwrap();
        assert_eq!(res1.narrative_mode, NarrativeMode::Grounded);
        assert_eq!(res1.citations.len(), 1);
        assert_eq!(res1.selected_event_ids.len(), 3);
        assert!(res1.analog_replay.is_some());
        assert!(res1.pnl_uncertainty.is_some());
        assert!(res1.severity_ladder.is_some());
        assert!(res1.regression_quality.is_some());
        assert_eq!(res1.benchmark_ticker.as_deref(), Some("QQQ"));
        assert!(res1.benchmark_pnl.is_some());
        assert!(res1.active_return.is_some());
        let bench_pnl = res1.benchmark_pnl.as_ref().unwrap();
        assert!(bench_pnl.by_factor_conditional_shapley.is_none());
        assert!(bench_pnl.by_factor_conditional_shapley_explicit.is_none());
        assert!(bench_pnl.by_factor_conditional_shapley_grouped.is_none());
        assert!(
            (res1.active_return.unwrap() - (res1.portfolio_pnl.total_pnl - bench_pnl.total_pnl))
                .abs()
                < 1e-12
        );
        // 3 Gemini calls: select_analogs + grounded_narrative + extract_structured_shocks
        assert_eq!(transport.call_count(), 3);
        assert_eq!(*p1.cache_hits.lock().unwrap(), vec![false]);

        // Canonical stored in cache MUST NOT carry benchmark overlay or NAV.
        let key = compute_scenario_cache_key(
            &req.scenario_text,
            &req.portfolio_key,
            &req.portfolio.holdings,
            &deps.config,
            req.market_date,
            None,
            None,
            req.language,
        )
        .unwrap();
        let stored = cache.inner.get_sync(&key).unwrap();
        assert!(stored["benchmark_ticker"].is_null());
        assert!(stored["active_return"].is_null());
        assert!(stored["portfolio_nav"].is_null());

        // Second run hits hot LRU (zero backend get_json calls, zero Gemini calls)
        let gets_before_hit = cache.get_calls.load(Ordering::SeqCst);
        let p2 = RecordingProgress::default();
        let res2 = run_scenario(&deps, &gemini, &req, &p2).await.unwrap();
        assert_eq!(transport.call_count(), 3);
        assert_eq!(cache.get_calls.load(Ordering::SeqCst), gets_before_hit);
        assert_eq!(*p2.cache_hits.lock().unwrap(), vec![true]);
        assert_eq!(
            *p2.stages.lock().unwrap(),
            vec![
                ("cache_check".to_string(), "start".to_string()),
                ("cache_hit".to_string(), "done".to_string()),
            ]
        );
        assert_eq!(res2.benchmark_ticker.as_deref(), Some("QQQ"));
        assert!((res2.portfolio_pnl.total_pnl - res1.portfolio_pnl.total_pnl).abs() < 1e-12);

        // skip_cache=true bypasses cache and re-runs Gemini
        let mut skip_req = req.clone();
        skip_req.skip_cache = true;
        let _res3 = run_scenario(&deps, &gemini, &skip_req, &NoopProgress)
            .await
            .unwrap();
        assert_eq!(transport.call_count(), 6);
    }

    #[tokio::test]
    async fn run_scenario_survives_cache_outage_and_benchmark_failure_fail_open() {
        let market = Arc::new(MockMarketProvider::new());
        market
            .fail_weekly_tickers
            .lock()
            .unwrap()
            .insert("QQQ".to_string());
        let cache = Arc::new(ConfigurableCache::new(false));
        cache.fail_get.store(true, Ordering::SeqCst);
        cache.fail_put.store(true, Ordering::SeqCst);
        let deps = make_deps(market, cache.clone());

        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let gemini = GeminiService::new(transport, &deps.config);
        let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");

        let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        assert_eq!(cache.get_calls.load(Ordering::SeqCst), 1);
        assert_eq!(cache.put_calls.load(Ordering::SeqCst), 1);
        // Benchmark failed open -> None rather than erroring a paid run.
        assert!(res.benchmark_ticker.is_none());
        assert!(res.benchmark_pnl.is_none());
        assert!(res.active_return.is_none());
    }

    #[tokio::test]
    async fn backdated_run_enforces_analog_only_end_date_filter_warm_bypass_and_vintage_drop() {
        let market = Arc::new(MockMarketProvider::new());
        // Simulate pre-2019 vintage where XLC has fewer than 40 observations.
        market
            .thin_factors
            .lock()
            .unwrap()
            .insert("XLC".to_string());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market.clone(), cache);

        // Pre-populate warm cache on live date to prove backdated run bypasses it.
        let _ = deps
            .warm_cache
            .get_factor_returns_with_history(deps.config.beta_lookback_weeks, market.as_ref())
            .await
            .unwrap();
        let calls_after_live_warm = market.weekly_calls.lock().unwrap().len();

        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "lehman-gfc-2008".to_string(),
                "euro-crisis-2010".to_string(),
            ],
            // Model proposes SPY plus vintage-dropped XLC -> XLC must be safely ignored by attribution.
            vec![("SPY", -0.12), ("XLC", -0.08)],
        ));
        let gemini = GeminiService::new(transport.clone(), &deps.config);

        // Pick a Saturday in 2018 -> resolves to Friday 2018-06-01.
        let requested_sat = d(2018, 6, 2);
        let expected_eff = d(2018, 6, 1);
        let expected_yf_end = expected_eff + Duration::days(1);

        let mut req = base_req(two_stock_portfolio(None), "custom");
        req.market_date = Some(requested_sat);

        let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        assert_eq!(res.market_date, expected_eff);
        assert_eq!(res.requested_as_of_date, Some(requested_sat));
        assert_eq!(res.narrative_mode, NarrativeMode::AnalogOnly);
        assert!(res.citations.is_empty());

        // Verify no Google Search call happened, and post-2018 events & XLC were excluded from prompts.
        let captured = transport.captured();
        assert!(captured.iter().all(|c| !c.use_google_search));
        assert!(!captured[0].user_message.contains("covid-crash-2020"));
        assert!(!captured[1].user_message.contains("\"name\": \"XLC\""));
        assert!(!captured[2].user_message.contains("\"name\": \"XLC\""));

        // Verify market calls passed `end = effective_as_of + 1d` and bypassed warm cache.
        {
            let calls = market.weekly_calls.lock().unwrap();
            let new_calls = &calls[calls_after_live_warm..];
            assert!(new_calls.len() >= 3);
            assert!(new_calls.iter().all(|c| c.end == Some(expected_yf_end)));
            assert!(new_calls.iter().any(|c| {
                c.lookback_weeks == Some(deps.config.beta_lookback_weeks) && c.start.is_none()
            }));
        }

        // Backdating prior to all events -> < MIN_ELIGIBLE_ANALOG_EVENTS -> Validation error.
        let mut too_old = req.clone();
        too_old.market_date = Some(d(1999, 1, 5));
        let err = run_scenario(&deps, &gemini, &too_old, &NoopProgress)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
        assert!(err.to_string().contains("eligible historical analogs"));
    }

    #[tokio::test]
    async fn analog_validation_rejects_unknown_and_out_of_range_ids() {
        let market = Arc::new(MockMarketProvider::new());
        let deps = make_deps(market, Arc::new(InMemoryCache::new()));

        // Unknown event ID
        let bad_id_transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "not-a-real-event".to_string(),
                "covid-crash-2020".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let gemini = GeminiService::new(bad_id_transport, &deps.config);
        let req = base_req(two_stock_portfolio(None), "custom");
        let err = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
        assert!(err.to_string().contains("not in the"));

        // Cardinality < 2 (pinned path)
        let mut pinned_one = req.clone();
        pinned_one.pinned_event_ids = Some(vec!["covid-crash-2020".to_string()]);
        let err = run_scenario(&deps, &gemini, &pinned_one, &NoopProgress)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
        assert!(err.to_string().contains("2 to 5"));

        // Cardinality > 5
        let six_ids = vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
            "brexit-2016".to_string(),
            "svb-banking-2023".to_string(),
            "china-deval-2015".to_string(),
            "taper-tantrum-2013".to_string(),
        ];
        let mut pinned_six = req;
        pinned_six.pinned_event_ids = Some(six_ids);
        let err = run_scenario(&deps, &gemini, &pinned_six, &NoopProgress)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
        assert!(err.to_string().contains("2 to 5"));
    }

    #[tokio::test]
    async fn cash_sentinel_dilutes_exposure_and_mtm_quantity_mode_remarks_on_hit() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market.clone(), cache.clone());

        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let gemini = GeminiService::new(transport.clone(), &deps.config);

        // Provisional weights intentionally differ from MTM weights.
        let mut prov_h = IndexMap::new();
        prov_h.insert("AAPL".to_string(), 0.4);
        prov_h.insert("MSFT".to_string(), 0.4);
        prov_h.insert("CASH".to_string(), 0.2);
        let provisional = Portfolio::new("MTM Cash Book", "mtm", prov_h, None).unwrap();

        // AAPL: 10 * $200 = $2000 (50%); MSFT: 2.5 * $400 = $1000 (25%); CASH: $1000 (25%); NAV = $4000
        let mut qtys = IndexMap::new();
        qtys.insert("AAPL".to_string(), 10.0);
        qtys.insert("MSFT".to_string(), 2.5);
        qtys.insert("CASH".to_string(), 1000.0);

        let mut req = base_req(provisional, "custom");
        req.position_quantities = Some(qtys.clone());
        req.reporting_currency = Some("USD".to_string());

        let res1 = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        assert!((res1.portfolio_nav.unwrap() - 4000.0).abs() < 1e-9);
        assert!((res1.portfolio_holdings["AAPL"] - 0.50).abs() < 1e-9);
        assert!((res1.portfolio_holdings["CASH"] - 0.25).abs() < 1e-9);
        assert_eq!(res1.portfolio_pnl.by_ticker_total["CASH"], 0.0);
        assert!(!res1
            .regression_quality
            .as_ref()
            .unwrap()
            .by_ticker
            .contains_key("CASH"));

        // Verify CASH was never requested and raw daily closes (auto_adjust=false) were used for MTM.
        for call in market.weekly_calls.lock().unwrap().iter() {
            assert!(!call.tickers.iter().any(|t| t == "CASH"));
        }
        let daily_calls = market.daily_calls.lock().unwrap().clone();
        for call in &daily_calls {
            assert!(!call.tickers.iter().any(|t| t == "CASH"));
        }
        assert!(daily_calls
            .iter()
            .any(|c| !c.auto_adjust && c.start.is_some() && c.end.is_some()));
        assert!(daily_calls.iter().any(|c| c.auto_adjust));

        // Canonical cached payload keeps position_quantities + reporting_currency, NOT nav/values.
        let key = compute_scenario_cache_key(
            &req.scenario_text,
            &req.portfolio_key,
            &req.portfolio.holdings,
            &deps.config,
            req.market_date,
            req.position_quantities.as_ref(),
            None,
            req.language,
        )
        .unwrap();
        let stored = cache.get_sync(&key).unwrap();
        assert!(stored["portfolio_nav"].is_null());
        assert!(stored["position_values"].is_null());
        assert_eq!(stored["reporting_currency"], json!("USD"));
        assert!(stored["position_quantities"].is_object());

        // Move AAPL mark price to $300 -> cache hit re-marks live NAV without calling Gemini!
        market
            .mark_overrides
            .lock()
            .unwrap()
            .insert("AAPL".to_string(), 300.0);
        let res2 = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        assert_eq!(transport.call_count(), 3);
        assert!((res2.portfolio_nav.unwrap() - 5000.0).abs() < 1e-9);

        // Fail-closed marking: stale mark (> 7 days) raises MarkingUnavailable.
        *market.stale_mark_offset_days.lock().unwrap() = 10;
        let err = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)));
    }

    #[tokio::test]
    async fn adjust_scenario_shocks_manual_prompt_rerun_expired_and_cache_outage() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(ConfigurableCache::new(false));
        let deps = make_deps(market, cache.clone());

        // Use 3 analogs so SPY/XLK/VIX have count == 3 (banded in [p10, p90]), and
        // test keep-or-remove via manual and prompt edits.
        let transport = Arc::new(DispatchGeminiTransport::new(|req| {
            if req.use_google_search {
                return Ok(GenerateContentResponse {
                    text: Some("Original grounded narrative.".to_string()),
                    grounding_chunks: vec![GroundingWebChunk {
                        uri: "https://example.org/orig".to_string(),
                        title: Some("Orig".to_string()),
                        raw: json!({"web": {"uri": "https://example.org/orig", "title": "Orig"}}),
                    }],
                    ..Default::default()
                });
            }
            let props = req
                .response_schema
                .as_ref()
                .unwrap()
                .get("properties")
                .and_then(Value::as_object)
                .unwrap();
            if props.contains_key("selected_events") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "selected_events": [
                                {"event_id": "covid-crash-2020", "why_relevant": "a"},
                                {"event_id": "lehman-gfc-2008", "why_relevant": "b"},
                                {"event_id": "svb-banking-2023", "why_relevant": "c"}
                            ],
                            "reasoning": "three analogs"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            if props.contains_key("factor_shocks") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "factor_shocks": [
                                {"factor": "SPY", "shock": -0.14, "reasoning": "orig spy"},
                                {"factor": "VIX", "shock": 0.55, "reasoning": "orig vix"}
                            ],
                            "periphery_shocks": [
                                {"ticker": "AAPL", "shock": -0.05, "reasoning": "orig idio"}
                            ],
                            "narrative": "echo"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            if props.contains_key("scope") {
                if req.user_message.contains("oil supply") {
                    return Ok(GenerateContentResponse {
                        text: Some(
                            json!({
                                "scope": "rerun_required",
                                "edits": [],
                                "rejection_reason": "Adding an oil supply shock requires rerunning."
                            })
                            .to_string(),
                        ),
                        ..Default::default()
                    });
                }
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "scope": "local",
                            "edits": [
                                {"factor": "VIX", "new_shock": 0.0, "reasoning": "Removed VIX per request."}
                            ],
                            "rejection_reason": null
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            unreachable!()
        }));
        let gemini = GeminiService::new(transport.clone(), &deps.config);

        let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");
        let orig = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        let key = compute_scenario_cache_key(
            &req.scenario_text,
            &req.portfolio_key,
            &req.portfolio.holdings,
            &deps.config,
            req.market_date,
            None,
            None,
            req.language,
        )
        .unwrap();

        // 1. XOR guard (both None or both Some -> Validation)
        let err = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: None,
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // 2. Manual adjustment: in-band re-tune of VIX (0.55 -> 0.60) + zero-removal test.
        let calls_before_manual = transport.call_count();
        let mut retune_ov = IndexMap::new();
        retune_ov.insert("SPY".to_string(), -0.14);
        retune_ov.insert("VIX".to_string(), 0.60);
        let retuned = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: Some(retune_ov),
                adjustment_text: None,
                benchmark: Some("QQQ".to_string()),
            },
        )
        .await
        .unwrap();
        assert_eq!(retuned.analog_replay, orig.analog_replay);
        assert_ne!(
            retuned.severity_ladder.as_ref().unwrap().base_pnl,
            orig.severity_ladder.as_ref().unwrap().base_pnl
        );

        let mut overrides = IndexMap::new();
        overrides.insert("SPY".to_string(), -0.14);
        overrides.insert("VIX".to_string(), 0.0);

        let manual = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: Some(overrides),
                adjustment_text: None,
                benchmark: Some("QQQ".to_string()),
            },
        )
        .await
        .unwrap();
        assert_eq!(transport.call_count(), calls_before_manual); // Zero LLM calls!
        assert_eq!(manual.narrative, orig.narrative);
        assert_eq!(manual.citations, orig.citations);
        assert_eq!(manual.analogs_selected, orig.analogs_selected);
        assert_eq!(manual.periphery_shocks, orig.periphery_shocks);
        assert_eq!(manual.factor_envelope, orig.factor_envelope);
        assert_eq!(manual.analog_replay, orig.analog_replay);
        assert_eq!(manual.adjustment_history.len(), 1);
        assert_eq!(
            manual.adjustment_history[0].kind,
            ShockAdjustmentKind::Manual
        );
        assert_eq!(
            manual.adjustment_history[0].changed_factors["VIX"],
            vec![0.55, 0.0]
        );
        assert_eq!(manual.benchmark_ticker.as_deref(), Some("QQQ"));
        // Canonical cache untouched (still has adjustment_history == []).
        let cached_after: ScenarioResult =
            serde_json::from_value(cache.inner.get_sync(&key).unwrap()).unwrap();
        assert!(cached_after.adjustment_history.is_empty());

        // 3. Prompt local edit -> calls Gemini once, removes VIX, preserves canonical fields.
        let prompt_adj = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: None,
                adjustment_text: Some("Remove the VIX shock".to_string()),
                benchmark: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(transport.call_count(), calls_before_manual + 1);
        assert_eq!(
            prompt_adj.adjustment_history[0].kind,
            ShockAdjustmentKind::Prompt
        );
        assert_eq!(prompt_adj.factor_shocks[1].shock, 0.0);
        assert_eq!(prompt_adj.narrative, orig.narrative);

        // 4. Prompt rerun_required -> NamiError::RerunRequired
        let err = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: None,
                adjustment_text: Some("Also model an oil supply shock".to_string()),
                benchmark: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NamiError::RerunRequired(_)));
        assert!(err.to_string().contains("oil supply"));

        // 5. Missing/expired key -> NamiError::Expired
        let err = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: "nonexistent-key".to_string(),
                overrides: Some(IndexMap::new()),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NamiError::Expired(_)));

        // 6. Cache backend outage -> NamiError::ScenarioCacheUnavailable (NOT Expired!)
        cache.fail_get.store(true, Ordering::SeqCst);
        let err = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key,
                overrides: Some(IndexMap::new()),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NamiError::ScenarioCacheUnavailable(_)));
    }

    #[tokio::test]
    async fn adjust_allows_free_tuning_for_low_evidence_factors_and_enforces_physical_bounds() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market, cache.clone());

        // Only 2 analogs -> every factor has count == 2 < 3; Phase 61 unlocks free tuning
        // within physical sanity bounds while keeping exact 0.0 removal.
        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let model = GeminiService::new(transport, &deps.config);
        let req = base_req(two_stock_portfolio(None), "custom");
        let _ = run_scenario(&deps, &model, &req, &NoopProgress)
            .await
            .unwrap();
        let key = compute_scenario_cache_key(
            &req.scenario_text,
            &req.portfolio_key,
            &req.portfolio.holdings,
            &deps.config,
            req.market_date,
            None,
            None,
            req.language,
        )
        .unwrap();

        // Re-tuning a count<3 factor to a realistic non-zero value succeeds cleanly.
        let mut tuned_ov = IndexMap::new();
        tuned_ov.insert("SPY".to_string(), -0.15);
        let tuned = adjust_scenario_shocks(
            &deps,
            &model,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: Some(tuned_ov),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap();
        assert!((tuned.factor_shocks[0].shock - (-0.15)).abs() < 1e-12);

        // Physically impossible equity move (<= -95%) is still rejected.
        let mut bad_ov = IndexMap::new();
        bad_ov.insert("SPY".to_string(), -0.99);
        let err = adjust_scenario_shocks(
            &deps,
            &model,
            &AdjustScenarioRequest {
                cache_key: key.clone(),
                overrides: Some(bad_ov),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // Setting it to 0.0 (remove) succeeds and produces exact 0.0 factor P&L.
        let mut remove_ov = IndexMap::new();
        remove_ov.insert("SPY".to_string(), 0.0);
        let ok = adjust_scenario_shocks(
            &deps,
            &model,
            &AdjustScenarioRequest {
                cache_key: key,
                overrides: Some(remove_ov),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ok.factor_shocks[0].shock, 0.0);
    }

    #[tokio::test]
    async fn llm_free_analytics_profile_replay_completion_and_stress_pack() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market, cache.clone());

        let mut h = IndexMap::new();
        h.insert("AAPL".to_string(), 0.5);
        h.insert("MSFT".to_string(), 0.3);
        h.insert("CASH".to_string(), 0.2);
        let book = Portfolio::new("Cash Mix", "test", h, Some("QQQ".to_string())).unwrap();

        // 1. Book profile
        let profile = compute_book_profile(&deps, &book).await.unwrap();
        assert_eq!(profile.portfolio_name, "Cash Mix");
        assert_eq!(profile.n_factors, 28);
        assert_eq!(profile.per_name.len(), 3);
        // Sorted descending by |weight|: AAPL (0.5), MSFT (0.3), CASH (0.2)
        assert_eq!(profile.per_name[0].ticker, "AAPL");
        assert!(profile.per_name[0].r2.is_some());
        assert_eq!(profile.per_name[2].ticker, "CASH");
        assert!(profile.per_name[2].r2.is_none());
        assert!(profile.idio_band_weekly > 0.0);

        // 2. Events replay (all 31 events, sorted worst-first)
        let replay = compute_events_replay(&deps, &book).await.unwrap();
        assert_eq!(replay.per_event.len(), 31);
        for w in replay.per_event.windows(2) {
            assert!(w[0].replay_pnl <= w[1].replay_pnl + 1e-12);
        }

        // 3. Shock completion (with portfolio -> populates anchored/completed P&L + Student-t)
        let mut anchors = IndexMap::new();
        anchors.insert("SPY".to_string(), -0.10);
        let comp = compute_shock_completion(&deps, &anchors, 4.0, None, Some(&book), None)
            .await
            .unwrap();
        assert_eq!(comp.dof, 1);
        assert!(comp.anchored_pnl.is_some());
        assert!(comp.completed_pnl.is_some());
        assert!(comp.completion_delta.is_some());
        assert!(comp.student_t_tail_prob.is_some());
        assert_eq!(comp.completed_shocks.len(), 28);

        // 4. Stress pack: seed 1 cached sample scenario (with long >240-char narrative & periphery)
        let first_sc = &SAMPLE_SCENARIOS[0];
        let msci = get_sample_portfolio("msci_world").unwrap();
        let live_day = latest_market_date();
        let ck = compute_scenario_cache_key_for_effective_date(
            first_sc.text,
            "msci_world",
            &msci.holdings,
            &deps.config,
            live_day,
            None,
            None,
            SupportedLanguage::En,
        )
        .unwrap();
        let long_narrative = "A".repeat(300);
        cache
            .put_json(
                &ck,
                &json!({
                    "factor_shocks": [
                        {"factor": "SPY", "shock": -0.11, "reasoning": "macro"},
                        {"factor": "XLK", "shock": -0.18, "reasoning": "tech"}
                    ],
                    "periphery_shocks": [
                        {"ticker": "NVDA", "shock": -0.50, "reasoning": "should be stripped"}
                    ],
                    "selected_event_ids": ["dotcom-crash-2000", "ai-capex-shock-2025"],
                    "narrative": long_narrative
                }),
            )
            .await
            .unwrap();

        let pack = compute_stress_pack(&deps, &book, None).await.unwrap();
        assert_eq!(pack.scenarios.len(), 9);
        assert_eq!(pack.benchmark_ticker.as_deref(), Some("QQQ"));
        assert_eq!(pack.summary.n_cached_macro, 1);
        assert_eq!(pack.summary.n_historical_median, 8);
        let cached_row = pack
            .scenarios
            .iter()
            .find(|s| s.key == first_sc.key)
            .unwrap();
        assert_eq!(cached_row.source, "cached_macro_shocks");
        assert_eq!(
            cached_row
                .narrative_summary
                .as_ref()
                .unwrap()
                .chars()
                .count(),
            240
        );
        assert!(cached_row.benchmark_pnl.is_some());
        assert!(cached_row.active_return.is_some());
    }

    #[tokio::test]
    async fn single_flight_serializes_same_key_allows_parallel_distinct_keys_and_handles_cap() {
        let sf = Arc::new(ScenarioSingleFlight::new());

        // 1. Same key serialized, computed once under double-check pattern, map cleaned up.
        let computed = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let sf_c = Arc::clone(&sf);
            let comp_c = Arc::clone(&computed);
            let bar_c = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar_c.wait().await;
                let guard = sf_c.acquire("same-key").await;
                assert!(guard.is_held());
                if comp_c.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(StdDuration::from_millis(25)).await;
                    comp_c.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(computed.load(Ordering::SeqCst), 1);
        assert_eq!(sf.inflight_count(), 0);

        // 2. Distinct keys overlap concurrently without blocking each other.
        let overlap_barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&overlap_barrier);
        let b2 = Arc::clone(&overlap_barrier);
        let sf1 = Arc::clone(&sf);
        let sf2 = Arc::clone(&sf);
        let (r1, r2) = tokio::join!(
            async move {
                let _g = sf1.acquire("key-a").await;
                tokio::time::timeout(StdDuration::from_secs(2), b1.wait())
                    .await
                    .unwrap();
            },
            async move {
                let _g = sf2.acquire("key-b").await;
                tokio::time::timeout(StdDuration::from_secs(2), b2.wait())
                    .await
                    .unwrap();
            }
        );
        let _ = (r1, r2);
        assert_eq!(sf.inflight_count(), 0);

        // 3. Cancellation while awaiting lock still decrements refcount & prunes slot.
        let held_guard = sf.acquire("cancel-key").await;
        let sf_waiter = Arc::clone(&sf);
        let waiter = tokio::spawn(async move {
            let _g = sf_waiter.acquire("cancel-key").await;
        });
        tokio::time::sleep(StdDuration::from_millis(15)).await;
        waiter.abort();
        let _ = waiter.await;
        drop(held_guard);
        assert_eq!(sf.inflight_count(), 0);

        // 4. Max-keys cap degrades gracefully to unserialized (is_held == false).
        let tiny = ScenarioSingleFlight::with_max_keys(2);
        let g1 = tiny.acquire("k1").await;
        let g2 = tiny.acquire("k2").await;
        let g3 = tiny.acquire("k3").await;
        assert!(g1.is_held());
        assert!(g2.is_held());
        assert!(!g3.is_held());
        assert_eq!(tiny.inflight_count(), 2);
        drop((g1, g2, g3));
        assert_eq!(tiny.inflight_count(), 0);
    }

    #[tokio::test]
    async fn japanese_language_is_threaded_and_uses_separate_cache_entry() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market, cache.clone());

        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let gemini = GeminiService::new(transport.clone(), &deps.config);

        let en_req = base_req(two_stock_portfolio(None), "custom");
        let mut ja_req = en_req.clone();
        ja_req.language = SupportedLanguage::Ja;

        let res_en = run_scenario(&deps, &gemini, &en_req, &NoopProgress)
            .await
            .unwrap();
        let res_ja = run_scenario(&deps, &gemini, &ja_req, &NoopProgress)
            .await
            .unwrap();

        assert_eq!(res_en.language, SupportedLanguage::En);
        assert_eq!(res_ja.language, SupportedLanguage::Ja);
        assert_eq!(cache.len(), 2);
        let captured = transport.captured();
        assert_eq!(captured.len(), 6);
        assert!(captured[3].user_message.contains("OUTPUT LANGUAGE"));
        assert!(captured[5].user_message.contains("OUTPUT LANGUAGE"));
    }

    #[tokio::test]
    async fn nav_scalar_overlay_and_shock_validation_retry_and_backdated_adjust() {
        let market = Arc::new(MockMarketProvider::new());
        market
            .thin_factors
            .lock()
            .unwrap()
            .insert("XLC".to_string());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market.clone(), cache.clone());

        // Attempt 1 proposes physically impossible VIX (4.5 > 3.5 log bound), attempt 2 fixes it.
        let extract_attempt = Arc::new(AtomicUsize::new(0));
        let ea = Arc::clone(&extract_attempt);
        let transport = Arc::new(DispatchGeminiTransport::new(move |req| {
            if req.response_schema.is_none() {
                return Ok(GenerateContentResponse {
                    text: Some("Analog-grounded retry narrative.".to_string()),
                    ..Default::default()
                });
            }
            let props = req
                .response_schema
                .as_ref()
                .unwrap()
                .get("properties")
                .and_then(Value::as_object)
                .unwrap();
            if props.contains_key("selected_events") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "selected_events": [
                                {"event_id": "lehman-gfc-2008", "why_relevant": "a"},
                                {"event_id": "euro-crisis-2010", "why_relevant": "b"},
                                {"event_id": "taper-tantrum-2013", "why_relevant": "c"}
                            ],
                            "reasoning": "three pre-2018 analogs"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            if props.contains_key("factor_shocks") {
                let n = ea.fetch_add(1, Ordering::SeqCst);
                let vix_shock = if n == 0 { 4.5 } else { 0.55 };
                if n > 0 {
                    assert!(req
                        .user_message
                        .contains("YOUR PREVIOUS PROPOSAL HAD THESE ISSUES"));
                }
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "factor_shocks": [
                                {"factor": "SPY", "shock": -0.14, "reasoning": "spy"},
                                {"factor": "VIX", "shock": vix_shock, "reasoning": "vix"},
                                {"factor": "XLC", "shock": -0.05, "reasoning": "vintage dropped"}
                            ],
                            "periphery_shocks": [],
                            "narrative": "echo"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            unreachable!()
        }));
        let gemini = GeminiService::new(transport, &deps.config);

        let mut req = base_req(two_stock_portfolio(None), "custom");
        req.market_date = Some(d(2018, 6, 1));
        req.portfolio_nav = Some(250_000.0);

        let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
            .await
            .unwrap();
        assert_eq!(extract_attempt.load(Ordering::SeqCst), 2);
        assert_eq!(res.portfolio_nav, Some(250_000.0));
        assert_eq!(res.reporting_currency.as_deref(), Some("USD"));

        let key = compute_scenario_cache_key(
            &req.scenario_text,
            &req.portfolio_key,
            &req.portfolio.holdings,
            &deps.config,
            req.market_date,
            None,
            None,
            req.language,
        )
        .unwrap();
        let stored = cache.get_sync(&key).unwrap();
        assert!(stored["portfolio_nav"].is_null());

        // Backdated adjustment must refetch with `end = 2018-06-02` and handle dropped XLC cleanly.
        let calls_before_adj = market.weekly_calls.lock().unwrap().len();
        let mut adj_ov = IndexMap::new();
        adj_ov.insert("SPY".to_string(), -0.14);
        adj_ov.insert("VIX".to_string(), 0.0);
        adj_ov.insert("XLC".to_string(), 0.0);
        let adj = adjust_scenario_shocks(
            &deps,
            &gemini,
            &AdjustScenarioRequest {
                cache_key: key,
                overrides: Some(adj_ov),
                adjustment_text: None,
                benchmark: None,
            },
        )
        .await
        .unwrap();
        {
            let calls = market.weekly_calls.lock().unwrap();
            let adj_calls = &calls[calls_before_adj..];
            assert!(adj_calls.len() >= 2);
            assert!(adj_calls.iter().all(|c| c.end == Some(d(2018, 6, 2))));
        }
        assert_eq!(adj.adjustment_history.len(), 1);

        // Clear pre-2019 thin-factor simulation for live covariance test.
        market.thin_factors.lock().unwrap().clear();

        // Explicit-exposure shock completion skips portfolio beta fetch entirely.
        let mut anchors = IndexMap::new();
        anchors.insert("SPY".to_string(), -0.10);
        let mut exp = IndexMap::new();
        exp.insert("SPY".to_string(), 1.2);
        let comp = compute_shock_completion(&deps, &anchors, 4.0, Some(&exp), None, None)
            .await
            .unwrap();
        assert!((comp.anchored_pnl.unwrap() - (-0.12)).abs() < 1e-12);
    }

    #[tokio::test]
    async fn second_pass_audit_vintage_anchors_macro_template_and_fallback_basis() {
        // 1. Pre-launch canonical factor (XLC) is dropped cleanly on backdated completion,
        //    while genuinely unknown factor keys still fail closed with Validation.
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market.clone(), cache);
        market
            .thin_factors
            .lock()
            .unwrap()
            .insert("XLC".to_string());

        let mut vintage_anchors = IndexMap::new();
        vintage_anchors.insert("SPY".to_string(), -0.10);
        vintage_anchors.insert("XLC".to_string(), -0.12);
        let comp = compute_shock_completion(
            &deps,
            &vintage_anchors,
            4.0,
            None,
            None,
            Some(d(2018, 6, 1)),
        )
        .await
        .unwrap();
        assert!(comp.anchors.contains_key("SPY"));
        assert!(!comp.anchors.contains_key("XLC"));

        let mut bad_anchors = IndexMap::new();
        bad_anchors.insert("SPY".to_string(), -0.10);
        bad_anchors.insert("NOT_A_FACTOR".to_string(), -0.05);
        let err =
            compute_shock_completion(&deps, &bad_anchors, 4.0, None, None, Some(d(2018, 6, 1)))
                .await
                .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // 2. extract_macro_template uses explicit LLM factor_shocks directly (never
        //    overwritten by advisory shock_completion).
        let v15_payload = json!({
            "factor_shocks": [
                {"factor": "SPY", "shock": -0.10, "reasoning": "a"},
                {"factor": "XLK", "shock": -0.14, "reasoning": "b"},
                {"factor": "VIX", "shock": 0.0, "reasoning": "removed"}
            ],
            "shock_completion": {
                "completed_shocks": {"SPY": -0.10, "XLK": -0.13, "TNX": -0.004}
            },
            "selected_event_ids": ["covid-crash-2020"],
            "narrative": "Stress narrative"
        });
        let tpl = extract_macro_template(&v15_payload).unwrap();
        assert_eq!(tpl.shocks.len(), 2);
        assert!((tpl.shocks["XLK"] - (-0.14)).abs() < 1e-12);
        assert!(!tpl.shocks.contains_key("TNX"));

        // 3a. Direct relative-basis pricing eliminates SPY double-counting and
        //     zero-holes while preserving exact directional exposure reconciliation.
        market.thin_factors.lock().unwrap().clear();
        let portfolio = two_stock_portfolio(None);
        let (factor_returns, factor_history) = deps
            .warm_cache
            .get_factor_returns_with_history(deps.config.beta_lookback_weeks, deps.market.as_ref())
            .await
            .unwrap();
        let ticker_prices = deps
            .market
            .fetch_weekly_prices(
                &portfolio.market_tickers(),
                None,
                None,
                Some(deps.config.beta_lookback_weeks),
            )
            .await
            .unwrap();
        let ticker_returns = ticker_prices.pct_change_weekly();
        let model = fit_book_model_in_relative_basis(
            &portfolio,
            &deps.config,
            &factor_returns,
            &ticker_returns,
        )
        .unwrap();

        let mut sparse_abs = IndexMap::new();
        sparse_abs.insert("SPY".to_string(), -0.10);
        sparse_abs.insert("XLK".to_string(), -0.14);
        sparse_abs.insert("TNX".to_string(), 0.008);

        let direct = portfolio_pnl_direct_relative(
            &portfolio,
            &model.betas_rel,
            &model.basis,
            &sparse_abs,
            None,
            factor_history.as_ref(),
            None,
            0.0,
            4.0,
        )
        .unwrap();
        let dot_direct: f64 = sparse_abs
            .iter()
            .map(|(f, &s)| {
                direct
                    .effective_anchor_exposures
                    .get(f)
                    .copied()
                    .unwrap_or(0.0)
                    * s
            })
            .sum();
        assert!(
            (direct.pnl.total_pnl - dot_direct).abs() < 1e-12,
            "direct total ({}) must equal exact sparse anchor exposure dot product ({})",
            direct.pnl.total_pnl,
            dot_direct
        );

        // 3b. For a full 28-factor vector, relative-basis pricing and betas_to_absolute
        //     pricing are algebraically identical to machine precision.
        let mut full_abs = IndexMap::new();
        for (idx, col) in factor_returns.columns.iter().enumerate() {
            let shock = if col == "SPY" {
                -0.10
            } else if col == "TNX" {
                0.008
            } else {
                -0.08 - 0.002 * (idx as f64)
            };
            full_abs.insert(col.clone(), shock);
        }
        let full_rel = model.basis.to_relative(&full_abs).unwrap();
        let pnl_rel = portfolio_pnl(&portfolio, &model.betas_rel, &full_rel, None, None).unwrap();
        let betas_abs = model.basis.betas_to_absolute(&model.betas_rel);
        let pnl_abs = portfolio_pnl(
            &portfolio,
            &betas_abs,
            &full_abs,
            None,
            factor_history.as_ref(),
        )
        .unwrap();
        assert!(
            (pnl_rel.total_pnl - pnl_abs.total_pnl).abs() < 1e-12,
            "full-vector absolute pricing ({}) must match relative-basis pricing ({})",
            pnl_abs.total_pnl,
            pnl_rel.total_pnl
        );
    }
}
