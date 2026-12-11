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

use chrono::{Duration, NaiveDate, Utc};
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
use nami_core::hashing::{default_regression_spec, scenario_cache_key, ScenarioCacheKeyInput};
use nami_core::matrix::{BetaMatrix, EventReturnsMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::{sample_benchmark, sample_portfolios, Portfolio, CASH_TICKER};
use nami_core::samples::{scenario_fallback_events, scenario_fallback_tags, SAMPLE_SCENARIOS};
use nami_core::schemas::{
    AnalogEventReturns, AnalogReplay, AnalogReplayEntry, AnalogSelection, BookProfileNameFit,
    BookProfileResponse, EventsReplayResponse, EventsReplayRow, FactorShock, MarkResult,
    NarrativeMode, PnLUncertainty, RegressionQuality, ScenarioResult, ShockAdjustment,
    ShockAdjustmentKind, ShockCompletionResponse, ShockEditScope, StressPackResponse,
    SupportedLanguage, TickerRegressionQuality,
};
use nami_core::traits::{JsonCache, MarketDataProvider, ProgressSink};
use nami_core::universe::{
    factor_prompt_descriptions, factor_universe_version, FactorPromptDescription, FACTORS,
};
use nami_core::{MIN_REGRESSION_WEEKS, REGRESSION_ESTIMATOR_ID};
use nami_data::{
    convert_weekly_returns_to_usd, fetch_factor_returns_with_history, fetch_regime_indicators,
    mark_book, WarmCache,
};
use nami_math::{
    analog_replay_pnl, build_market_regime_context, complete_and_score_shocks,
    compute_envelope_from_matrix, compute_severity_ladder, empirical_shocks_for_tags,
    envelope_from_map, envelope_to_map, estimate_betas_for_portfolio, generate_risk_diagnostics,
    portfolio_idio_band, portfolio_pnl, score_stress_pack, select_vintage_factors,
    shrunk_covariance, validate_factor_overrides, validate_shock_proposal,
    warm_full_conditional_explainer, StressScenarioSpec, DEFAULT_MIN_BACKGROUND_ROWS,
};

use crate::gemini_client::{GeminiService, ProposeShocksRequest};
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
#[derive(Debug)]
pub struct ScenarioSingleFlight {
    inflight: Arc<StdMutex<HashMap<String, SingleFlightSlot>>>,
    max_keys: usize,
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
        }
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

/// Resolve the display benchmark ticker: explicit request wins, else portfolio's
/// benchmark, else the sample portfolio's configured benchmark.
pub fn resolve_benchmark(
    portfolio: &Portfolio,
    resolved_key: &str,
    benchmark: Option<&str>,
) -> Option<String> {
    if let Some(b) = benchmark {
        if !b.is_empty() {
            let trimmed = b.trim().to_ascii_uppercase();
            return if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
    }
    if let Some(ref b) = portfolio.benchmark {
        let trimmed = b.trim().to_ascii_uppercase();
        if !trimmed.is_empty() {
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

fn estimate_betas_cash_aware(
    portfolio: &Portfolio,
    config: &Config,
    factor_returns: &TimeSeriesMatrix,
    ticker_returns: &TimeSeriesMatrix,
) -> Result<(BetaMatrix, IndexMap<String, TickerRegressionStats>)> {
    if !portfolio.holdings.contains_key(CASH_TICKER) {
        return estimate_betas_for_portfolio(
            portfolio,
            ticker_returns,
            factor_returns,
            config.ridge_alpha,
            MIN_REGRESSION_WEEKS,
        );
    }

    let market_holdings: IndexMap<String, f64> = portfolio
        .holdings
        .iter()
        .filter(|(t, _)| t.as_str() != CASH_TICKER)
        .map(|(t, &w)| (t.clone(), w))
        .collect();
    let raw_total: f64 = market_holdings.values().sum();
    let total = if raw_total == 0.0 { 1.0 } else { raw_total };
    let normalized: IndexMap<String, f64> = market_holdings
        .into_iter()
        .map(|(t, w)| (t, w / total))
        .collect();
    let beta_portfolio = Portfolio::new(
        portfolio.name.clone(),
        portfolio.description.clone(),
        normalized,
        portfolio.benchmark.clone(),
    )?;

    let (mut betas, stats) = estimate_betas_for_portfolio(
        &beta_portfolio,
        ticker_returns,
        factor_returns,
        config.ridge_alpha,
        MIN_REGRESSION_WEEKS,
    )?;

    // Inject all-zero CASH beta row; stats deliberately carries NO entry for CASH.
    let n_factors = betas.factors.len();
    betas.tickers.push(CASH_TICKER.to_string());
    betas.rows.push(vec![0.0_f64; n_factors]);
    Ok((betas, stats))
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
    betas: &BetaMatrix,
    returns_matrix: &EventReturnsMatrix,
) -> AnalogReplay {
    let mut entries = Vec::with_capacity(returns_matrix.event_ids.len());
    for (idx, event_id) in returns_matrix.event_ids.iter().enumerate() {
        let row_map = returns_matrix.row_map(idx);
        let (replay_pnl, covered) = analog_replay_pnl(portfolio, betas, &row_map);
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
    stats: &IndexMap<String, TickerRegressionStats>,
    holdings: &IndexMap<String, f64>,
    window_calendar_days: &[i64],
) -> Option<PnLUncertainty> {
    if window_calendar_days.is_empty() {
        return None;
    }
    let horizon_weeks = median_i64(window_calendar_days) / 7.0;
    let (weekly, band) = portfolio_idio_band(stats, holdings, horizon_weeks);
    Some(PnLUncertainty {
        band_1sigma: band,
        portfolio_idio_vol_weekly: weekly,
        horizon_weeks,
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
        Some(result.market_date + Duration::days(1))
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

    let bench_betas = match cached_betas {
        Some(b) => b,
        None => {
            let owned_factor_returns;
            let factor_returns: &TimeSeriesMatrix = match prefetched_factor_returns {
                Some(fr) => fr,
                None => {
                    let (fr, _) = if is_backdated {
                        fetch_factor_returns_with_history(
                            deps.market.as_ref(),
                            deps.config.beta_lookback_weeks,
                            yf_end,
                            DEFAULT_MIN_BACKGROUND_ROWS,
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
                    owned_bench_returns = bench_prices.pct_change_weekly();
                    &owned_bench_returns
                }
            };

            let (betas, _) = estimate_betas_for_portfolio(
                &bench_portfolio,
                benchmark_returns,
                factor_returns,
                deps.config.ridge_alpha,
                MIN_REGRESSION_WEEKS,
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

    // Only apply shocks whose factor exists in the benchmark's vintage beta matrix.
    let mut bench_shocks: IndexMap<String, f64> = IndexMap::new();
    for fs in &result.factor_shocks {
        if bench_betas.factor_index(&fs.factor).is_some() {
            bench_shocks.insert(fs.factor.clone(), fs.shock);
        }
    }

    let bench_pnl = portfolio_pnl(&bench_portfolio, &bench_betas, &bench_shocks, None, None)?;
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
        Some(effective_as_of + Duration::days(1))
    } else {
        None
    };

    // 6. Concurrent market fetch (portfolio prices, benchmark background task,
    //    factor returns+history, and fail-open regime indicators).
    progress.stage("market", "start");
    let benchmark_handle: Option<tokio::task::JoinHandle<Result<TimeSeriesMatrix>>> =
        benchmark_ticker.clone().map(|bt| {
            let market = Arc::clone(&deps.market);
            let lookback = deps.config.beta_lookback_weeks;
            tokio::spawn(async move {
                market
                    .fetch_weekly_prices(&[bt], None, yf_end, Some(lookback))
                    .await
            })
        });

    let market_tickers = portfolio_obj.market_tickers();
    let (prices_res, factors_res, regime_prices, fred_curves) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if is_backdated {
                fetch_factor_returns_with_history(
                    deps.market.as_ref(),
                    deps.config.beta_lookback_weeks,
                    yf_end,
                    DEFAULT_MIN_BACKGROUND_ROWS,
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

    // 8. Market regime context snapshot.
    let market_context = build_market_regime_context(
        effective_as_of,
        Some(&factor_returns),
        Some(&ticker_prices),
        Some(&portfolio_obj.holdings),
        regime_prices.as_ref(),
        fred_curves.as_ref(),
    );
    progress.stage("market", "done");

    // 9. Background engine-prep task overlapping the Gemini chain.
    let prep_portfolio = portfolio_obj.clone();
    let prep_config = deps.config.clone();
    let prep_market = Arc::clone(&deps.market);
    let prep_factor_returns = factor_returns.clone();
    let prep_factor_history = factor_history.clone();

    let betas_handle: tokio::task::JoinHandle<
        Result<(BetaMatrix, IndexMap<String, TickerRegressionStats>)>,
    > = tokio::spawn(async move {
        let local_returns = ticker_prices.pct_change_weekly();
        let t_returns =
            convert_weekly_returns_to_usd(&local_returns, prep_market.as_ref(), yf_end).await?;
        tokio::task::spawn_blocking(move || {
            let (betas, stats) = estimate_betas_cash_aware(
                &prep_portfolio,
                &prep_config,
                &prep_factor_returns,
                &t_returns,
            )?;
            if let Some(ref hist) = prep_factor_history {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    warm_full_conditional_explainer(
                        &betas,
                        &prep_portfolio.holdings,
                        hist,
                        DEFAULT_MIN_BACKGROUND_ROWS,
                    );
                }));
            }
            Ok((betas, stats))
        })
        .await
        .map_err(|e| NamiError::Internal(format!("Beta preparation task failed: {e}")))?
    });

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

    // 13. Join background betas & compute analog replay.
    progress.stage("betas", "start");
    let (betas, regression_stats) = betas_handle
        .await
        .map_err(|e| NamiError::Internal(format!("Beta preparation task join failed: {e}")))??;
    let analog_replay = build_analog_replay(&portfolio_obj, &betas, &returns_matrix);
    progress.stage("betas", "done");

    // 14. Attribution (filter vintage-dropped factors, strip CASH periphery, run in spawn_blocking).
    progress.stage("attribution", "start");
    let vintage_dropped_set: HashSet<&str> =
        vintage_dropped_factors.iter().map(String::as_str).collect();
    let mut applied_factor_shocks: IndexMap<String, f64> = IndexMap::new();
    for fs in &shock_out.factor_shocks {
        if !vintage_dropped_set.contains(fs.factor.as_str())
            || betas.factor_index(&fs.factor).is_some()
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

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_betas = betas.clone();
    let pnl_history = factor_history.clone();
    let portfolio_pnl_model = tokio::task::spawn_blocking(move || {
        portfolio_pnl(
            &pnl_portfolio,
            &pnl_betas,
            &applied_factor_shocks,
            Some(&applied_periphery_shocks),
            pnl_history.as_ref(),
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Attribution task join failed: {e}")))??;
    progress.stage("attribution", "done");

    // 15. Analytical summary blocks & diagnostics.
    let factor_envelope = envelope_to_map(&envelope);
    let regression_quality = build_regression_quality(&regression_stats, &deps.config);
    let window_days: Vec<i64> = per_event_returns
        .iter()
        .map(|r| r.window_calendar_days)
        .collect();
    let pnl_uncertainty =
        build_pnl_uncertainty(&regression_stats, &portfolio_obj.holdings, &window_days);
    let periphery_total: f64 = portfolio_pnl_model.by_ticker_periphery.values().sum();
    let severity_ladder = compute_severity_ladder(
        &portfolio_obj,
        &betas,
        &shock_out.factor_shocks,
        &factor_envelope,
        periphery_total,
    );
    let risk_diagnostics = generate_risk_diagnostics(
        &shock_out.factor_shocks,
        &envelope,
        factor_history.as_ref(),
        &portfolio_pnl_model,
        Some(&portfolio_obj.holdings),
        Some(&shock_out.periphery_shocks),
        Some(&regression_quality),
        Some(&analog_replay),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );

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
        match handle.await {
            Ok(Ok(bench_prices)) => {
                benchmark_returns = Some(bench_prices.pct_change_weekly());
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
                reasonings.insert(
                    factor.clone(),
                    format!("Manual override: {factor} set to {val:.4}."),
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
        Some(canonical.market_date + Duration::days(1))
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
            if canonical_is_backdated {
                fetch_factor_returns_with_history(
                    deps.market.as_ref(),
                    deps.config.beta_lookback_weeks,
                    yf_end,
                    DEFAULT_MIN_BACKGROUND_ROWS,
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
                adj_benchmark_returns = Some(bench_prices.pct_change_weekly());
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

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_config = deps.config.clone();
    let pnl_factor_returns = factor_returns.clone();
    let pnl_factor_history = factor_history.clone();
    let pnl_new_shocks = new_shocks.clone();

    let (betas, regression_stats, portfolio_pnl_model) = tokio::task::spawn_blocking(move || {
        let (betas, stats) = estimate_betas_cash_aware(
            &pnl_portfolio,
            &pnl_config,
            &pnl_factor_returns,
            &ticker_returns,
        )?;
        let mut applied_shocks = IndexMap::new();
        for (factor, val) in &pnl_new_shocks {
            if !adj_dropped_factors.contains(factor) || betas.factor_index(factor).is_some() {
                applied_shocks.insert(factor.clone(), *val);
            }
        }
        let pnl = portfolio_pnl(
            &pnl_portfolio,
            &betas,
            &applied_shocks,
            Some(&periph_map),
            pnl_factor_history.as_ref(),
        )?;
        Ok::<_, NamiError>((betas, stats, pnl))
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

    let regression_quality = build_regression_quality(&regression_stats, &deps.config);
    let window_days: Vec<i64> = canonical
        .analog_event_returns
        .as_ref()
        .map(|recs| recs.iter().map(|r| r.window_calendar_days).collect())
        .unwrap_or_default();
    let pnl_uncertainty = build_pnl_uncertainty(
        &regression_stats,
        &canonical.portfolio_holdings,
        &window_days,
    );
    let periphery_total: f64 = portfolio_pnl_model.by_ticker_periphery.values().sum();
    let severity_ladder = compute_severity_ladder(
        &portfolio_obj,
        &betas,
        &new_factor_shocks,
        &canonical.factor_envelope,
        periphery_total,
    );
    let risk_diagnostics = generate_risk_diagnostics(
        &new_factor_shocks,
        &canonical_envelope,
        factor_history.as_ref(),
        &portfolio_pnl_model,
        Some(&canonical.portfolio_holdings),
        Some(&canonical.periphery_shocks),
        Some(&regression_quality),
        canonical.analog_replay.as_ref(),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );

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

async fn book_betas(
    deps: &ScenarioEngineDeps,
    book: &Portfolio,
) -> Result<(BetaMatrix, IndexMap<String, TickerRegressionStats>, String)> {
    let market_tickers = book.market_tickers();
    let (prices_res, factors_res) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            None,
            Some(deps.config.beta_lookback_weeks),
        ),
        deps.warm_cache.get_factor_returns_with_history(
            deps.config.beta_lookback_weeks,
            deps.market.as_ref(),
        ),
    );
    let prices = prices_res?;
    let (factor_returns, _history) = factors_res?;
    let local_returns = prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), None).await?;
    let as_of = ticker_returns
        .dates
        .iter()
        .max()
        .ok_or_else(|| {
            NamiError::InsufficientHistory(
                "No weekly return dates available for portfolio.".to_string(),
            )
        })?
        .format("%Y-%m-%d")
        .to_string();

    let book_owned = book.clone();
    let config_owned = deps.config.clone();
    let (betas, stats) = tokio::task::spawn_blocking(move || {
        estimate_betas_cash_aware(&book_owned, &config_owned, &factor_returns, &ticker_returns)
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Book betas task failed: {e}")))??;

    Ok((betas, stats, as_of))
}

/// LLM-free pre-scenario book profile: portfolio factor exposures, per-name fit
/// quality sorted descending by weight, and weekly ±1σ idio dispersion floor.
pub async fn compute_book_profile(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<BookProfileResponse> {
    let (betas, stats, as_of) = book_betas(deps, portfolio).await?;
    let factor_exposures = betas.portfolio_exposures(&portfolio.holdings);
    let idio_band_weekly: f64 = stats
        .iter()
        .map(|(t, s)| {
            let w = portfolio.holdings.get(t).copied().unwrap_or(0.0);
            (w * s.idio_vol_weekly).powi(2)
        })
        .sum::<f64>()
        .sqrt();

    let mut sorted_holdings: Vec<(&String, f64)> =
        portfolio.holdings.iter().map(|(t, &w)| (t, w)).collect();
    sorted_holdings.sort_by(|a, b| b.1.total_cmp(&a.1));

    let per_name: Vec<BookProfileNameFit> = sorted_holdings
        .into_iter()
        .map(|(ticker, weight)| {
            let s = stats.get(ticker);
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

    Ok(BookProfileResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        factor_exposures,
        per_name,
        idio_band_weekly,
        n_factors: betas.factors.len(),
    })
}

/// LLM-free all-events replay: pushes every registry event's realized factor
/// returns through the portfolio's current betas, sorted worst-first.
pub async fn compute_events_replay(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<EventsReplayResponse> {
    let (betas_res, matrix_res) = tokio::join!(
        book_betas(deps, portfolio),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
    );
    let (betas, _stats, as_of) = betas_res?;
    let matrix = matrix_res?;
    let events = load_events()?;

    let mut per_event = Vec::with_capacity(matrix.event_ids.len());
    for (idx, event_id) in matrix.event_ids.iter().enumerate() {
        let event = events.get(event_id).ok_or_else(|| {
            NamiError::Internal(format!("Event '{event_id}' missing from registry"))
        })?;
        let row_map = matrix.row_map(idx);
        let (replay_pnl, covered) = analog_replay_pnl(portfolio, &betas, &row_map);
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

    Ok(EventsReplayResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        n_factors: betas.factors.len(),
        per_event,
    })
}

/// Zero-LLM coherent scenario completion + Mahalanobis plausibility score.
pub async fn compute_shock_completion(
    deps: &ScenarioEngineDeps,
    anchors: &IndexMap<String, f64>,
    horizon_weeks: f64,
    exposures: Option<&IndexMap<String, f64>>,
    portfolio: Option<&Portfolio>,
) -> Result<ShockCompletionResponse> {
    if exposures.is_none() {
        if let Some(book) = portfolio {
            let (cov_res, betas_res) = tokio::join!(
                deps.warm_cache.get_factor_covariance(
                    deps.config.beta_lookback_weeks,
                    deps.market.as_ref(),
                    shrunk_covariance,
                ),
                book_betas(deps, book),
            );
            let (cov, delta) = cov_res?;
            let (betas, _stats, _as_of) = betas_res?;
            let resolved_exposures = betas.portfolio_exposures(&book.holdings);
            return complete_and_score_shocks(
                anchors,
                &cov,
                delta,
                horizon_weeks,
                Some(&resolved_exposures),
            );
        }
    }

    let (cov, delta) = deps
        .warm_cache
        .get_factor_covariance(
            deps.config.beta_lookback_weeks,
            deps.market.as_ref(),
            shrunk_covariance,
        )
        .await?;
    complete_and_score_shocks(anchors, &cov, delta, horizon_weeks, exposures)
}

struct MacroTemplate {
    shocks: IndexMap<String, f64>,
    analog_ids: Vec<String>,
    summary: Option<String>,
}

fn extract_macro_template(cached_payload: &Value) -> Option<MacroTemplate> {
    let raw_shocks = cached_payload.get("factor_shocks")?.as_array()?;
    if raw_shocks.is_empty() {
        return None;
    }
    let mut shocks = IndexMap::new();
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
        if val.is_finite() {
            shocks.insert(factor.to_string(), val);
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
    let benchmark_ticker = resolve_benchmark(portfolio, "custom", benchmark);
    let live_as_of = latest_market_date();

    let (betas_res, matrix_res, bench_betas) = tokio::join!(
        book_betas(deps, portfolio),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
        async {
            let bt = benchmark_ticker.as_deref()?;
            if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
                bt,
                live_as_of,
                deps.config.beta_lookback_weeks,
                deps.config.ridge_alpha,
            ) {
                return Some(cached);
            }
            let mut h = IndexMap::new();
            h.insert(bt.to_string(), 1.0);
            let Ok(bench_portfolio) = Portfolio::new(bt, format!("Benchmark {bt}"), h, None) else {
                return None;
            };
            match book_betas(deps, &bench_portfolio).await {
                Ok((b_betas, _stats, _as_of)) => {
                    deps.warm_cache.remember_benchmark_betas(
                        bt,
                        live_as_of,
                        deps.config.beta_lookback_weeks,
                        deps.config.ridge_alpha,
                        b_betas.clone(),
                    );
                    Some(b_betas)
                }
                Err(err) => {
                    tracing::warn!("Stress-pack benchmark betas unavailable for {bt}: {err}");
                    None
                }
            }
        },
    );

    let (betas, _stats, as_of) = betas_res?;
    let matrix = matrix_res?;
    let events = load_events()?;
    let samples = sample_portfolios()?;

    // Parallelize template lookups across the 9 curated scenarios while preserving
    // canonical scenario order (natively Send via Semaphore + join_all).
    let concurrency = STRESS_PACK_MAX_CONCURRENT_LOOKUPS
        .min(SAMPLE_SCENARIOS.len())
        .max(1);
    let sem = Arc::new(Semaphore::new(concurrency));
    let matrix_ref = &matrix;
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
                                empirical_shocks_for_tags(matrix_ref, events, tags, preferred_ids);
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
    let specs: Vec<StressScenarioSpec> = ordered.into_iter().map(|(_, s)| s).collect();

    Ok(score_stress_pack(
        portfolio,
        &betas,
        &specs,
        &as_of,
        benchmark_ticker.as_deref(),
        bench_betas.as_ref(),
    ))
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

    /// Deterministic synthetic market provider supporting full 26-factor weekly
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
                    "^VIX" => 0.25 + u * 0.60,  // [+0.25, +0.85]
                    "SPY" => -0.25 + u * 0.20,  // [-0.25, -0.05]
                    "XLK" => -0.28 + u * 0.22,  // [-0.28, -0.06]
                    "ACWI" => -0.24 + u * 0.19, // [-0.24, -0.05]
                    "SHY" => 0.002 + u * 0.008, // [+0.002, +0.010]
                    _ => -0.20 + u * 0.25,      // [-0.20, +0.05]
                };
                row_start.push(100.0);
                row_end.push(100.0 * (1.0 + ret));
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
    async fn adjust_enforces_keep_or_remove_for_low_evidence_factors() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market, cache.clone());

        // Only 2 analogs -> every factor has count == 2 < 3 -> keep-or-remove only!
        let transport = Arc::new(DispatchGeminiTransport::standard(
            vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            vec![("SPY", -0.10)],
        ));
        let gemini = GeminiService::new(transport, &deps.config);
        let req = base_req(two_stock_portfolio(None), "custom");
        let _ = run_scenario(&deps, &gemini, &req, &NoopProgress)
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

        // Trying to re-tune a count<3 factor to a different non-zero value is rejected.
        let mut bad_ov = IndexMap::new();
        bad_ov.insert("SPY".to_string(), -0.15);
        let err = adjust_scenario_shocks(
            &deps,
            &gemini,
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

        // Setting it to 0.0 (remove) succeeds.
        let mut remove_ov = IndexMap::new();
        remove_ov.insert("SPY".to_string(), 0.0);
        let ok = adjust_scenario_shocks(
            &deps,
            &gemini,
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
        assert_eq!(profile.n_factors, 26);
        assert_eq!(profile.per_name.len(), 3);
        // Sorted descending by weight: AAPL (0.5), MSFT (0.3), CASH (0.2)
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

        // 3. Shock completion (with portfolio -> populates anchored/completed P&L)
        let mut anchors = IndexMap::new();
        anchors.insert("SPY".to_string(), -0.10);
        let comp = compute_shock_completion(&deps, &anchors, 4.0, None, Some(&book))
            .await
            .unwrap();
        assert_eq!(comp.dof, 1);
        assert!(comp.anchored_pnl.is_some());
        assert!(comp.completed_pnl.is_some());
        assert!(comp.completion_delta.is_some());
        assert_eq!(comp.completed_shocks.len(), 26);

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

        // Attempt 1 proposes out-of-band VIX (0.10 < p10), attempt 2 fixes it inside [p10, p90].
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
                let vix_shock = if n == 0 { 0.05 } else { 0.55 };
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
        let comp = compute_shock_completion(&deps, &anchors, 4.0, Some(&exp), None)
            .await
            .unwrap();
        assert!((comp.anchored_pnl.unwrap() - (-0.12)).abs() < 1e-12);
    }
}
