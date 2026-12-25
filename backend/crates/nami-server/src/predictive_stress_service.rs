//! Unified admin-only Predictive Stress Testing service shared identically by
//! HTTP routes (`/api/predictive-stress/*`) and the embedded OAuth 2.1 MCP server (`/mcp`).
//!
//! Guarantees:
//! - Disabled by default behind `config.predictive_stress_enabled` (`PREDICTIVE_STRESS_ENABLED=false`).
//! - Owner-scoped across scenario sets, runs, exports, jobs, forecasts, and monthly spend.
//! - Zero AI calls on page open, reading history, changing holdings, baseline runs,
//!   saved scenario replays, or read-only MCP tools.
//! - Zero network I/O inside the Monte Carlo path loop (offloaded to `spawn_blocking`).
//! - Experimental predictive stress results never enter automated optimization.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use chrono::{Duration, NaiveDate, Utc};
use http::StatusCode;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use nami_core::calendar::latest_market_date;
use nami_core::instruments::resolve_instrument;
use nami_core::matrix::{BetaMatrix, TimeSeriesMatrix};
use nami_core::portfolio::CASH_TICKER;
use nami_core::predictive_stress::{
    decode_predictive_run_json, deterministic_snapshot_id, populate_v2_seed_metadata,
    DataQualitySummary, ExcludedExposureInfo, ForecastValidationSummary, HypotheticalPositionEdit,
    MissingHistoryInfo, PredictiveCostEstimate, PredictiveForecastRecord, PredictiveJobState,
    PredictiveJobStatusRecord, PredictiveMarketSnapshotSummary, PredictiveRunHistoryReport,
    PredictiveRunMode, PredictiveRunRepairBackup, PredictiveRunRepairItem,
    PredictiveRunRepairReport, PredictiveRunSettings, PredictiveScenarioSetRecord,
    PredictiveSimulationTier, PredictiveStressRunRecord, StaleTickerInfo,
    PREDICTIVE_RUN_STORAGE_VERSION, PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE,
    PREDICTIVE_STRESS_DEFAULT_HORIZON_WEEKS, PREDICTIVE_STRESS_DISCLAIMER,
    PREDICTIVE_STRESS_SAMPLER_VERSION,
};
use nami_core::universe::factor_universe_version;
use nami_core::wealth::{
    PricingStatus, RiskCoverageStatus, RiskProxyMode, UnifiedPortfolioSelector,
};
use nami_core::MIN_REGRESSION_WEEKS;
use nami_data::{convert_weekly_returns_to_usd, fetch_fx_to_usd, fx_pair_for_currency, mark_book};
use nami_llm::predictive_stress::{
    estimate_refresh_cost, refresh_predictive_scenario_set, RefreshScenarioSetOutcome,
    RefreshScenarioSetRequest,
};
use nami_math::predictive_stress::{
    compute_forecast_validation_summary, run_predictive_stress_simulation,
    PredictiveSimulationInput, SimulationBookInput, SimulationPositionInput, WhatIfBookVariant,
    RECOMMENDED_FHS_WEEKS,
};
use nami_math::{estimate_betas_stats_and_residuals_tiered, fit_equity_relative_basis};

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, map_run_error, map_store_error, ApiError};
use crate::state::AppState;
use crate::wealth_service;

/// Default owner identifier for single-tenant passcode admin sessions.
pub const DEFAULT_ADMIN_OWNER_ID: &str = "admin";

// ============================================================================
// Service Request / Response Contracts
// ============================================================================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EstimateRefreshInput {
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: f64,
    #[serde(default)]
    pub theme_prompt: Option<String>,
    #[serde(default)]
    pub enable_search: bool,
    #[serde(default = "default_scenario_count_target")]
    pub scenario_count_target: usize,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshScenariosInput {
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: f64,
    #[serde(default)]
    pub theme_prompt: Option<String>,
    #[serde(default)]
    pub enable_search: bool,
    #[serde(default)]
    pub use_fallback_no_ai: bool,
    #[serde(default = "default_scenario_count_target")]
    pub scenario_count_target: usize,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunBaselineInput {
    /// One or more book selectors (saved portfolio, group, multi-portfolio, sample, or hypothetical).
    #[serde(default)]
    pub selectors: Vec<UnifiedPortfolioSelector>,
    /// Convenience single selector if `selectors` is omitted.
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: f64,
    #[serde(default)]
    pub tier: PredictiveSimulationTier,
    #[serde(default)]
    pub num_paths: Option<usize>,
    #[serde(default)]
    pub batch_size: Option<usize>,
    #[serde(default = "default_seed")]
    pub seed: u64,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub threshold_losses_pct: Vec<f64>,
    #[serde(default)]
    pub threshold_loss_reporting: Option<f64>,
    #[serde(default)]
    pub hypothetical_edits: Vec<HypotheticalPositionEdit>,
    #[serde(default)]
    pub hypothetical_label: Option<String>,
    #[serde(default)]
    pub allow_stale_data: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayScenarioSetInput {
    pub scenario_set_id: String,
    #[serde(default)]
    pub selectors: Vec<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub selected_scenario_ids: Vec<String>,
    /// Optional explicit user weights (e.g. `{"baseline": 0.7, "semi_yen_shock": 0.3}`).
    /// When omitted, scenarios are kept strictly separate.
    #[serde(default)]
    pub scenario_weights: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub tier: PredictiveSimulationTier,
    #[serde(default)]
    pub num_paths: Option<usize>,
    #[serde(default)]
    pub batch_size: Option<usize>,
    #[serde(default = "default_seed")]
    pub seed: u64,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub threshold_losses_pct: Vec<f64>,
    #[serde(default)]
    pub threshold_loss_reporting: Option<f64>,
    #[serde(default)]
    pub hypothetical_edits: Vec<HypotheticalPositionEdit>,
    #[serde(default)]
    pub hypothetical_label: Option<String>,
    #[serde(default)]
    pub allow_stale_replay: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordForecastOutcomeInput {
    pub forecast_id: String,
    /// Realized 1-week portfolio loss in decimal (positive = loss, e.g. `0.06` = 6% loss; `-0.02` = 2% gain).
    pub realized_loss_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastsOverviewResponse {
    pub summary: ForecastValidationSummary,
    pub forecasts: Vec<PredictiveForecastRecord>,
}

fn default_horizon_weeks() -> f64 {
    PREDICTIVE_STRESS_DEFAULT_HORIZON_WEEKS
}

fn default_scenario_count_target() -> usize {
    3
}

fn default_seed() -> u64 {
    42
}

// ============================================================================
// Feature Flag & Owner Helpers
// ============================================================================

/// Enforce that `PREDICTIVE_STRESS_ENABLED=true` is configured before executing any operation.
pub fn require_feature_enabled(state: &AppState) -> std::result::Result<(), ApiError> {
    if !state.config.predictive_stress_enabled {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "feature_disabled",
            "Predictive Stress Testing is disabled by default. Set PREDICTIVE_STRESS_ENABLED=true to enable this experimental admin feature.",
        ));
    }
    Ok(())
}

/// Check staleness of a persisted scenario set relative to `latest_market_date()`.
pub fn annotate_scenario_set_staleness(
    state: &AppState,
    mut rec: PredictiveScenarioSetRecord,
) -> PredictiveScenarioSetRecord {
    let latest = latest_market_date();
    let max_stale = state.config.predictive_stress_stale_days;
    if let Ok(snap_date) = NaiveDate::parse_from_str(&rec.market_as_of_date, "%Y-%m-%d") {
        let age = (latest - snap_date).num_days();
        if age > max_stale {
            rec.is_stale = true;
            rec.stale_reason = Some(format!(
                "Scenario set market snapshot ({}) is {age} day(s) behind latest market close ({latest}), exceeding stale threshold ({max_stale}d). Refresh or pass allow_stale_replay=true.",
                rec.market_as_of_date
            ));
        } else {
            rec.is_stale = false;
            rec.stale_reason = None;
        }
    }
    rec
}

// ============================================================================
// Shared Point-in-Time Market Snapshot Builder
// ============================================================================

struct LoadedMarketContext {
    as_of_date: NaiveDate,
    factor_returns_weekly: TimeSeriesMatrix,
    snapshot_summary: PredictiveMarketSnapshotSummary,
    stale_days: i64,
    is_stale: bool,
}

async fn load_aligned_market_context(
    state: &AppState,
    requested_as_of: Option<NaiveDate>,
) -> std::result::Result<LoadedMarketContext, ApiError> {
    let latest_mkt = latest_market_date();
    let as_of = requested_as_of.unwrap_or(latest_mkt);
    if as_of > latest_mkt {
        return Err(ApiError::unprocessable(format!(
            "Requested as_of_date ({as_of}) cannot be in the future (latest market date {latest_mkt})."
        )));
    }

    let lookback = state.config.beta_lookback_weeks;
    let is_backdated = as_of < latest_mkt;
    let end_exclusive = if is_backdated {
        Some(as_of + Duration::days(1))
    } else {
        None
    };

    let (factor_returns_weekly, _) = if is_backdated {
        state
            .deps
            .warm_cache
            .get_vintage_factor_returns_with_history(
                lookback,
                end_exclusive.unwrap(),
                state.deps.market.as_ref(),
            )
            .await
            .map_err(map_free_engine_error)?
    } else {
        state
            .deps
            .warm_cache
            .get_factor_returns_with_history(lookback, state.deps.market.as_ref())
            .await
            .map_err(map_free_engine_error)?
    };

    // Filter strictly <= as_of_date
    let mut dates = Vec::new();
    let mut rows = Vec::new();
    for (d, r) in factor_returns_weekly
        .dates
        .iter()
        .zip(factor_returns_weekly.rows.iter())
    {
        if *d <= as_of && r.iter().all(|v| v.is_finite()) {
            dates.push(*d);
            rows.push(r.clone());
        }
    }
    let clean_factors = TimeSeriesMatrix {
        dates,
        columns: factor_returns_weekly.columns.clone(),
        rows,
    };

    let latest_factor_date = clean_factors.dates.last().copied().ok_or_else(|| {
        ApiError::unavailable("No complete weekly factor observations available.")
    })?;

    let stale_days = (latest_mkt - latest_factor_date).num_days().max(0);
    // Weekly Monday bars naturally lag up to ~7 calendar days from Friday close; flag staleness
    // when factor bars lag more than `max(7, stale_days_threshold)` behind latest_market_date.
    let factor_stale_limit = state.config.predictive_stress_stale_days.max(7);
    let is_stale = !is_backdated && stale_days > factor_stale_limit;

    // Compute current 1-week trailing volatility per factor for prompt grounding & snapshot summary.
    let mut factor_vols = IndexMap::new();
    let n_rows = clean_factors.n_rows();
    for (ci, fname) in clean_factors.columns.iter().enumerate() {
        let mut sum = 0.0;
        for r in &clean_factors.rows {
            sum += r[ci];
        }
        let mean = if n_rows > 0 {
            sum / (n_rows as f64)
        } else {
            0.0
        };
        let var = if n_rows > 1 {
            clean_factors
                .rows
                .iter()
                .map(|r| {
                    let d = r[ci] - mean;
                    d * d
                })
                .sum::<f64>()
                / ((n_rows - 1) as f64)
        } else {
            0.0
        };
        factor_vols.insert(fname.clone(), var.max(0.0).sqrt());
    }

    // Fail-open regime indicators for VIX / TNX context in snapshot summary (zero holdings!).
    // Respect `as_of` date so backdated runs never leak live VIX/TNX or live FX!
    let live_as_of = latest_market_date();
    let is_backdated = as_of < live_as_of;
    let regime_opt = state
        .deps
        .warm_cache
        .get_regime_indicators_for_date(52, as_of, state.deps.market.as_ref())
        .await;
    let latest_col = |mat: &TimeSeriesMatrix, col: &str| -> Option<f64> {
        let ci = mat.col_index(col)?;
        mat.dates
            .iter()
            .zip(mat.rows.iter())
            .rev()
            .find(|(d, r)| **d <= as_of && r[ci].is_finite())
            .map(|(_, r)| r[ci])
    };
    let vix_level = regime_opt.as_ref().and_then(|m| latest_col(m, "^VIX"));
    let vix3m_level = regime_opt.as_ref().and_then(|m| latest_col(m, "^VIX3M"));
    let vix_term_ratio = match (vix_level, vix3m_level) {
        (Some(v), Some(v3)) if v3 > 0.0 => Some(v / v3),
        _ => None,
    };
    let us10y_yield_pct = regime_opt.as_ref().and_then(|m| latest_col(m, "^TNX"));
    let fx_disp = state
        .deps
        .warm_cache
        .get_display_fx_rates(is_backdated.then_some(as_of), state.deps.market.as_ref())
        .await;
    let usdjpy_spot = fx_disp.rates.get("JPY").copied();
    let curated_status = state.deps.warm_cache.curated_factor_status().await;
    let curated_as_of = curated_status.and_then(|s| s.as_of_date);

    let canonical_snap_payload = format!(
        "as_of={}|latest_factor={}|rows={}|univ={}|curated={}",
        as_of,
        latest_factor_date,
        clean_factors.n_rows(),
        factor_universe_version(),
        curated_as_of.as_deref().unwrap_or("none")
    );
    let market_snapshot_id = deterministic_snapshot_id("msnap", &canonical_snap_payload);

    let summary = PredictiveMarketSnapshotSummary {
        market_snapshot_id,
        market_as_of_date: as_of.format("%Y-%m-%d").to_string(),
        latest_factor_date: latest_factor_date.format("%Y-%m-%d").to_string(),
        factor_history_weeks: clean_factors.n_rows(),
        factor_universe_version: factor_universe_version().to_string(),
        curated_snapshot_as_of: curated_as_of,
        vix_level,
        vix_term_ratio,
        us10y_yield_pct,
        usdjpy_spot,
        factor_current_1w_vol: factor_vols,
    };

    Ok(LoadedMarketContext {
        as_of_date: as_of,
        factor_returns_weekly: clean_factors,
        snapshot_summary: summary,
        stale_days,
        is_stale,
    })
}

// ============================================================================
// Public Service Operations (Shared Identically by HTTP & MCP)
// ============================================================================

/// Read-only pre-refresh cost & budget estimate (zero Gemini calls!).
pub async fn estimate_refresh(
    state: &AppState,
    owner_id: &str,
    input: &EstimateRefreshInput,
) -> std::result::Result<PredictiveCostEstimate, ApiError> {
    require_feature_enabled(state)?;
    if !input.horizon_weeks.is_finite() || input.horizon_weeks < 1.0 {
        return Err(ApiError::unprocessable(
            "horizon_weeks must be >= 1.0 (weekly calibration never infers sub-weekly risk).",
        ));
    }
    let mkt = load_aligned_market_context(state, input.as_of_date).await?;
    let req = RefreshScenarioSetRequest {
        owner_id: owner_id.to_string(),
        market_snapshot: mkt.snapshot_summary,
        horizon_weeks: input.horizon_weeks,
        theme_prompt: input.theme_prompt.clone(),
        enable_search: input.enable_search,
        use_fallback_no_ai: false,
        scenario_count_target: input.scenario_count_target,
    };
    Ok(estimate_refresh_cost(&state.config, state.store.as_ref(), &req).await)
}

/// Explicit scenario-set refresh (paid Gemini call with fail-closed budget & retry guardrails,
/// OR explicit zero-AI deterministic fallback).
pub async fn refresh_scenario_set(
    state: &AppState,
    owner_id: &str,
    input: &RefreshScenariosInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<(PredictiveScenarioSetRecord, PredictiveJobStatusRecord), ApiError> {
    require_feature_enabled(state)?;
    let job_id = format!("psjob_{}", Uuid::new_v4().simple());
    let now = Utc::now();
    let mut job = PredictiveJobStatusRecord {
        job_id: job_id.clone(),
        owner_id: owner_id.to_string(),
        kind: if input.use_fallback_no_ai {
            "refresh_fallback_no_ai".to_string()
        } else {
            "refresh_gemini".to_string()
        },
        state: PredictiveJobState::Running,
        created_at: now,
        updated_at: now,
        result_id: None,
        error: None,
        paid_calls: 0,
    };
    state.record_predictive_job(job.clone());

    let mkt = match load_aligned_market_context(state, input.as_of_date).await {
        Ok(m) => m,
        Err(err) => {
            job.state = PredictiveJobState::Failed;
            job.updated_at = Utc::now();
            job.error = Some(err.body.to_string());
            state.record_predictive_job(job);
            return Err(err);
        }
    };

    let req = RefreshScenarioSetRequest {
        owner_id: owner_id.to_string(),
        market_snapshot: mkt.snapshot_summary,
        horizon_weeks: input.horizon_weeks,
        theme_prompt: input.theme_prompt.clone(),
        enable_search: input.enable_search,
        use_fallback_no_ai: input.use_fallback_no_ai,
        scenario_count_target: input.scenario_count_target,
    };

    let outcome: RefreshScenarioSetOutcome = match refresh_predictive_scenario_set(
        &state.config,
        Arc::clone(&state.store),
        Arc::clone(&state.gemini_transport),
        Arc::clone(&state.predictive_refresh_sf),
        &req,
    )
    .await
    {
        Ok(o) => o,
        Err(err) => {
            let api_err = match &err {
                nami_core::errors::NamiError::ValidationList(errs) => ApiError::coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_ai_output",
                    format!("Model scenario set rejected: {}", errs.join("; ")),
                ),
                nami_core::errors::NamiError::StoreUnavailable(msg) => ApiError::coded(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "budget_unverifiable",
                    msg.clone(),
                ),
                _ => map_run_error(err),
            };
            job.state = PredictiveJobState::Failed;
            job.updated_at = Utc::now();
            job.error = Some(api_err.body.to_string());
            state.record_predictive_job(job);
            return Err(api_err);
        }
    };

    let rec = annotate_scenario_set_staleness(state, outcome.record);
    job.state = PredictiveJobState::Succeeded;
    job.updated_at = Utc::now();
    job.result_id = Some(rec.id.clone());
    job.paid_calls = rec.cost_telemetry.paid_calls;
    state.record_predictive_job(job.clone());

    state
        .audit(
            "predictive_stress.refresh",
            "predictive_scenario_set",
            Some(rec.id.clone()),
            ctx,
        )
        .await;

    Ok((rec, job))
}

/// Run a statistical FHS baseline simulation with ZERO AI calls.
pub async fn run_baseline(
    state: &AppState,
    owner_id: &str,
    input: &RunBaselineInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PredictiveStressRunRecord, ApiError> {
    require_feature_enabled(state)?;
    let selectors = resolve_selector_list(&input.selectors, input.selector.as_ref());
    let num_paths = input
        .num_paths
        .unwrap_or_else(|| input.tier.default_paths());
    let batch_size = input.batch_size.unwrap_or(
        state
            .config
            .predictive_stress_batch_size
            .max(PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE),
    );

    execute_simulation_run(
        state,
        owner_id,
        SimulationRunArgs {
            mode: if input.hypothetical_edits.is_empty() {
                PredictiveRunMode::Baseline
            } else {
                PredictiveRunMode::WhatIf
            },
            scenario_set: None,
            selected_scenario_ids: Vec::new(),
            scenario_weights: None,
            selectors,
            horizon_weeks: input.horizon_weeks,
            num_paths,
            batch_size,
            seed: input.seed,
            reporting_currency: input.reporting_currency.clone(),
            as_of_date: input.as_of_date,
            threshold_losses_pct: input.threshold_losses_pct.clone(),
            threshold_loss_reporting: input.threshold_loss_reporting,
            hypothetical_edits: input.hypothetical_edits.clone(),
            hypothetical_label: input.hypothetical_label.clone(),
            allow_stale_replay: input.allow_stale_data,
        },
        ctx,
    )
    .await
}

/// Replay a previously saved, validated scenario set with ZERO AI calls across any
/// selected books, groups, hypothetical edits, or optional user weights.
pub async fn replay_scenario_set(
    state: &AppState,
    owner_id: &str,
    input: &ReplayScenarioSetInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PredictiveStressRunRecord, ApiError> {
    require_feature_enabled(state)?;
    let raw_set = state
        .store
        .get_predictive_scenario_set(&input.scenario_set_id, owner_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Saved scenario set '{}' not found for current owner.",
                input.scenario_set_id
            ))
        })?;
    let scenario_set = annotate_scenario_set_staleness(state, raw_set);

    if scenario_set.is_stale && !input.allow_stale_replay {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "stale_data",
            scenario_set.stale_reason.unwrap_or_else(|| {
                "Saved scenario set is stale; refresh explicitly or pass allow_stale_replay=true."
                    .to_string()
            }),
        ));
    }

    let selectors = resolve_selector_list(&input.selectors, input.selector.as_ref());
    let num_paths = input
        .num_paths
        .unwrap_or_else(|| input.tier.default_paths());
    let batch_size = input.batch_size.unwrap_or(
        state
            .config
            .predictive_stress_batch_size
            .max(PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE),
    );

    execute_simulation_run(
        state,
        owner_id,
        SimulationRunArgs {
            mode: if input.hypothetical_edits.is_empty() {
                PredictiveRunMode::ConditionalReplay
            } else {
                PredictiveRunMode::WhatIf
            },
            scenario_set: Some(scenario_set),
            selected_scenario_ids: input.selected_scenario_ids.clone(),
            scenario_weights: input.scenario_weights.clone(),
            selectors,
            horizon_weeks: PREDICTIVE_STRESS_DEFAULT_HORIZON_WEEKS,
            num_paths,
            batch_size,
            seed: input.seed,
            reporting_currency: input.reporting_currency.clone(),
            as_of_date: input.as_of_date,
            threshold_losses_pct: input.threshold_losses_pct.clone(),
            threshold_loss_reporting: input.threshold_loss_reporting,
            hypothetical_edits: input.hypothetical_edits.clone(),
            hypothetical_label: input.hypothetical_label.clone(),
            allow_stale_replay: input.allow_stale_replay,
        },
        ctx,
    )
    .await
}

fn resolve_selector_list(
    selectors: &[UnifiedPortfolioSelector],
    single: Option<&UnifiedPortfolioSelector>,
) -> Vec<UnifiedPortfolioSelector> {
    if !selectors.is_empty() {
        selectors.to_vec()
    } else if let Some(s) = single {
        vec![s.clone()]
    } else {
        vec![UnifiedPortfolioSelector::default()]
    }
}

struct SimulationRunArgs {
    mode: PredictiveRunMode,
    scenario_set: Option<PredictiveScenarioSetRecord>,
    selected_scenario_ids: Vec<String>,
    scenario_weights: Option<IndexMap<String, f64>>,
    selectors: Vec<UnifiedPortfolioSelector>,
    horizon_weeks: f64,
    num_paths: usize,
    batch_size: usize,
    seed: u64,
    reporting_currency: Option<String>,
    as_of_date: Option<NaiveDate>,
    threshold_losses_pct: Vec<f64>,
    threshold_loss_reporting: Option<f64>,
    hypothetical_edits: Vec<HypotheticalPositionEdit>,
    hypothetical_label: Option<String>,
    allow_stale_replay: bool,
}

/// The book's FX rates plus those a cash edit in a currency the book does not hold needs.
async fn fx_rates_for_cash_edits(
    book_rates: &IndexMap<String, f64>,
    edits: &[HypotheticalPositionEdit],
    reporting_currency: &str,
    as_of: NaiveDate,
    market: &dyn nami_core::traits::MarketDataProvider,
) -> std::result::Result<IndexMap<String, f64>, ApiError> {
    let mut rates = book_rates.clone();
    let reporting = reporting_currency.trim().to_ascii_uppercase();
    for edit in edits {
        if !edit.action.trim().eq_ignore_ascii_case("add_cash") || edit.notional_reporting.is_some()
        {
            continue;
        }
        let Some(ccy) = edit
            .currency
            .as_deref()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty() && *c != reporting && !rates.contains_key(c))
        else {
            continue;
        };
        let usd_per_unit = fetch_fx_to_usd(&[ccy.clone(), reporting.clone()], as_of, market)
            .await
            .map_err(|e| {
                ApiError::unprocessable(format!("Cannot evaluate add_cash in {ccy}: {e}"))
            })?;
        let rate = usd_per_unit[&ccy].0 / usd_per_unit[&reporting].0;
        rates.insert(ccy, rate);
    }
    Ok(rates)
}

fn apply_hypothetical_edits_in_memory(
    base_positions: &[SimulationPositionInput],
    base_nav: f64,
    edits: &[HypotheticalPositionEdit],
    reporting_currency: &str,
    fx_rates_to_reporting: &IndexMap<String, f64>,
    price_by_ticker_reporting: &HashMap<String, f64>,
    catalog: &[nami_core::wealth::InstrumentRecord],
) -> std::result::Result<(Vec<SimulationPositionInput>, f64), ApiError> {
    let mut positions = base_positions.to_vec();
    let rep_up = reporting_currency.trim().to_ascii_uppercase();

    for (ei, edit) in edits.iter().enumerate() {
        let ticker = edit.ticker.trim().to_ascii_uppercase();
        let action = edit.action.trim().to_ascii_lowercase();
        let edit_ccy = edit
            .currency
            .as_deref()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| rep_up.clone());

        let delta_mv = match action.as_str() {
            "add_cash" => match (edit.notional_reporting, edit.quantity_delta) {
                (Some(notional), _) => notional,
                (None, Some(amount)) => {
                    let fx_to_rep = if edit_ccy == rep_up {
                        1.0
                    } else {
                        *fx_rates_to_reporting.get(&edit_ccy).ok_or_else(|| {
                            ApiError::unprocessable(format!(
                                "Cannot evaluate add_cash in {edit_ccy}: no FX rate to {rep_up} on the simulation date (provide notional_reporting instead)."
                            ))
                        })?
                    };
                    amount * fx_to_rep
                }
                (None, None) => 0.0,
            },
            "add_notional" => edit.notional_reporting.unwrap_or(0.0),
            "set_weight" => {
                let w_delta = edit.weight_delta.unwrap_or(0.0);
                w_delta * base_nav.abs()
            }
            "add_shares" => {
                let px_rep = *price_by_ticker_reporting.get(&ticker).ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Cannot evaluate add_shares for '{ticker}': no market mark available on the simulation date (provide notional_reporting or a priced ticker instead of inventing a placeholder price)."
                    ))
                })?;
                let shares = edit.quantity_delta.unwrap_or(0.0);
                if shares < 0.0 {
                    return Err(ApiError::unprocessable(format!(
                        "add_shares for '{ticker}' needs a positive quantity_delta (got {shares}); use remove_shares to sell."
                    )));
                }
                shares * px_rep
            }
            "remove_shares" => {
                let px_rep = *price_by_ticker_reporting.get(&ticker).ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Cannot evaluate remove_shares for '{ticker}': no market mark available on the simulation date."
                    ))
                })?;
                -(edit.quantity_delta.unwrap_or(0.0).abs() * px_rep)
            }
            "set_shares" => {
                let px_rep = *price_by_ticker_reporting.get(&ticker).ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Cannot evaluate set_shares for '{ticker}': no market mark available on the simulation date."
                    ))
                })?;
                let target_mv = edit.target_quantity.unwrap_or(0.0) * px_rep;
                let existing_mv: f64 = positions
                    .iter()
                    .filter(|p| p.ticker.eq_ignore_ascii_case(&ticker))
                    .map(|p| p.market_value_reporting)
                    .sum();
                target_mv - existing_mv
            }
            _ => edit.notional_reporting.unwrap_or(0.0),
        };

        if !delta_mv.is_finite() || delta_mv.abs() <= 1e-12 {
            continue;
        }

        let is_cash =
            action == "add_cash" || ticker == CASH_TICKER || ticker.eq_ignore_ascii_case(&edit_ccy);
        if let Some(existing) = positions
            .iter_mut()
            .find(|p| p.ticker.eq_ignore_ascii_case(&ticker) && p.is_cash_like == is_cash)
        {
            existing.market_value_reporting += delta_mv;
        } else {
            // Resolve built-in/custom catalog risk proxy for newly added What-If instruments
            let inst = resolve_instrument(None, &ticker, &ticker, None, catalog);
            let mut pw = IndexMap::new();
            let mut hedged_to = None;
            let mut unhedged_proxies = Vec::new();
            if !is_cash && !ticker.is_empty() {
                if let Some(i) = inst {
                    if !i.risk_proxy.proxy_weights.is_empty() {
                        pw = i.risk_proxy.proxy_weights.clone();
                        if i.risk_proxy.currency_hedged {
                            hedged_to = i.risk_proxy.hedge_currency.clone();
                            unhedged_proxies = i.risk_proxy.unhedged_proxies.clone();
                        }
                    } else {
                        pw.insert(i.ticker.to_ascii_uppercase(), 1.0);
                    }
                } else {
                    pw.insert(ticker.clone(), 1.0);
                }
            }
            positions.push(SimulationPositionInput {
                position_id: format!("whatif_{ei}_{ticker}"),
                ticker: if is_cash && ticker.is_empty() {
                    edit_ccy.clone()
                } else {
                    ticker
                },
                name: inst
                    .map(|i| format!("Hypothetical {}", i.name))
                    .unwrap_or_else(|| format!("Hypothetical {}", edit.ticker)),
                currency: edit_ccy,
                market_value_reporting: delta_mv,
                is_cash_like: is_cash,
                is_excluded: false,
                proxy_weights: pw,
                currency_hedged_to: hedged_to,
                unhedged_proxies,
                tags: edit.tags.clone(),
            });
        }
    }

    let after_nav: f64 = positions.iter().map(|p| p.market_value_reporting).sum();
    Ok((positions, after_nav))
}

async fn execute_simulation_run(
    state: &AppState,
    owner_id: &str,
    args: SimulationRunArgs,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PredictiveStressRunRecord, ApiError> {
    let started = Instant::now();
    let job_id = format!("psjob_{}", Uuid::new_v4().simple());
    let now = Utc::now();
    let mut job = PredictiveJobStatusRecord {
        job_id: job_id.clone(),
        owner_id: owner_id.to_string(),
        kind: format!("{:?}", args.mode).to_ascii_lowercase(),
        state: PredictiveJobState::Running,
        created_at: now,
        updated_at: now,
        result_id: None,
        error: None,
        paid_calls: 0,
    };
    state.record_predictive_job(job.clone());

    let res = execute_simulation_run_inner(state, owner_id, &job_id, args, started).await;
    match res {
        Ok(record) => {
            job.state = PredictiveJobState::Succeeded;
            job.updated_at = Utc::now();
            job.result_id = Some(record.id.clone());
            job.paid_calls = 0;
            state.record_predictive_job(job);
            state
                .audit(
                    "predictive_stress.simulate",
                    "predictive_stress_run",
                    Some(record.id.clone()),
                    ctx,
                )
                .await;
            Ok(record)
        }
        Err(err) => {
            job.state = PredictiveJobState::Failed;
            job.updated_at = Utc::now();
            job.error = Some(err.body.to_string());
            state.record_predictive_job(job);
            Err(err)
        }
    }
}

async fn execute_simulation_run_inner(
    state: &AppState,
    owner_id: &str,
    job_id: &str,
    args: SimulationRunArgs,
    started: Instant,
) -> std::result::Result<PredictiveStressRunRecord, ApiError> {
    let mkt = load_aligned_market_context(state, args.as_of_date).await?;
    let mut stale_warnings = Vec::new();
    let mut any_stale = mkt.is_stale;
    if mkt.is_stale {
        stale_warnings.push(format!(
            "Factor history latest bar ({}) lags latest market date by {} days.",
            mkt.snapshot_summary.latest_factor_date, mkt.stale_days
        ));
    }
    if let Some(ref ss) = args.scenario_set {
        if ss.is_stale {
            any_stale = true;
            if let Some(ref r) = ss.stale_reason {
                stale_warnings.push(r.clone());
            }
        }
    }
    if any_stale && !args.allow_stale_replay {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "stale_data",
            format!(
                "Market data or saved scenario set is stale: {}. Refresh data/scenario set or explicitly set allow_stale_replay=true.",
                stale_warnings.join(" ")
            ),
        ));
    }

    let reporting_ccy = args
        .reporting_currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .or_else(|| {
            args.selectors
                .first()
                .and_then(|s| s.reporting_currency.clone())
                .map(|c| c.to_ascii_uppercase())
        })
        .unwrap_or_else(|| "USD".to_string());

    let catalog = wealth_service::list_merged_instruments(state).await?;

    // Resolve and value EVERY selected book independently using Nami's MTM valuation engine.
    let mut raw_books = Vec::with_capacity(args.selectors.len());
    let mut all_modeled_tickers: BTreeSet<String> = BTreeSet::new();
    let mut all_fx_currencies: BTreeSet<String> = BTreeSet::new();
    if reporting_ccy != "USD" && reporting_ccy != "JPY" {
        all_fx_currencies.insert(reporting_ccy.clone());
    }

    let mut primary_val_manifest: Option<nami_core::wealth::RunManifest> = None;
    for (bi, raw_sel) in args.selectors.iter().enumerate() {
        let mut sel = raw_sel.clone();
        sel.reporting_currency = Some(reporting_ccy.clone());
        match sel.as_of_date {
            Some(d) if d > mkt.as_of_date => {
                return Err(ApiError::unprocessable(format!(
                    "Selector as_of_date ({d}) cannot be later than simulation market as_of_date ({}).",
                    mkt.as_of_date
                )));
            }
            None => {
                sel.as_of_date = Some(mkt.as_of_date);
            }
            _ => {}
        }
        let (resolved, val) =
            wealth_service::evaluate_selector_mtm(state, &sel, HashMap::new()).await?;
        if primary_val_manifest.is_none() {
            primary_val_manifest = val.run_manifest.clone();
        }

        let book_id = sel
            .group_id
            .clone()
            .or(sel.dynamic_group_id.clone())
            .or(sel.portfolio_id.clone())
            .or(sel.portfolio_key.clone())
            .unwrap_or_else(|| format!("book_{}", bi + 1));

        let mut sim_positions = Vec::with_capacity(val.positions.len());
        let mut stale_tickers = Vec::new();
        let mut excluded_positions = Vec::new();
        let mut price_by_ticker_rep = HashMap::new();

        for vp in &val.positions {
            let mv_rep = vp.reporting_market_value.unwrap_or(0.0);
            if let (Some(px_loc), Some(fx_r)) = (vp.current_price_local, vp.fx_rate_to_reporting) {
                let px_rep = px_loc * vp.unit_multiplier * fx_r;
                if px_rep.is_finite() && px_rep > 0.0 {
                    price_by_ticker_rep.insert(vp.ticker.to_ascii_uppercase(), px_rep);
                }
            }
            let ccy_up = vp.original_currency.trim().to_ascii_uppercase();

            if matches!(
                vp.pricing_status,
                PricingStatus::Stale | PricingStatus::Missing
            ) {
                let days = vp
                    .valuation_date
                    .as_deref()
                    .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                    .map(|d| (mkt.as_of_date - d).num_days().max(0))
                    .unwrap_or(999);
                stale_tickers.push(StaleTickerInfo {
                    ticker: vp.ticker.clone(),
                    last_price_date: vp.valuation_date.clone(),
                    stale_days: days,
                    reason: format!("Pricing status: {:?}", vp.pricing_status),
                });
            }

            let is_cash =
                vp.asset_class.is_cash_like() || vp.ticker.eq_ignore_ascii_case(CASH_TICKER);

            if is_cash {
                sim_positions.push(SimulationPositionInput {
                    position_id: vp.position_id.clone(),
                    ticker: if vp.ticker.is_empty() {
                        ccy_up.clone()
                    } else {
                        vp.ticker.clone()
                    },
                    name: vp.instrument_name.clone(),
                    currency: ccy_up,
                    market_value_reporting: mv_rep,
                    is_cash_like: true,
                    is_excluded: false,
                    proxy_weights: IndexMap::new(),
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vp.tags.clone(),
                });
                continue;
            }

            // Determine risk proxy weights for modeled positions.
            let inst = resolve_instrument(
                vp.instrument_id.as_deref(),
                &vp.ticker,
                &vp.instrument_name,
                vp.isin.as_deref(),
                &catalog,
            );
            let mut proxy_weights = IndexMap::new();
            let mut hedged_to: Option<String> = None;
            let mut unhedged_proxies = Vec::new();
            let mut is_excluded =
                vp.risk_coverage_status == RiskCoverageStatus::Unmodeled || vp.is_liability;

            if !is_excluded {
                if let Some(i) = inst {
                    if !i.risk_proxy.proxy_weights.is_empty()
                        && i.risk_proxy.mode != RiskProxyMode::Unmodeled
                    {
                        proxy_weights = i.risk_proxy.proxy_weights.clone();
                        if i.risk_proxy.currency_hedged {
                            hedged_to = i
                                .risk_proxy
                                .hedge_currency
                                .clone()
                                .or_else(|| i.hedged_currency.clone());
                            unhedged_proxies = i.risk_proxy.unhedged_proxies.clone();
                        }
                    } else if i.risk_proxy.mode == RiskProxyMode::Unmodeled {
                        is_excluded = true;
                    }
                }
                if !is_excluded && proxy_weights.is_empty() && !vp.ticker.trim().is_empty() {
                    proxy_weights.insert(vp.ticker.trim().to_ascii_uppercase(), 1.0);
                }
                if proxy_weights.is_empty() {
                    is_excluded = true;
                }
            }

            if is_excluded {
                excluded_positions.push(ExcludedExposureInfo {
                    position_id: vp.position_id.clone(),
                    ticker: vp.ticker.clone(),
                    name: vp.instrument_name.clone(),
                    currency: ccy_up.clone(),
                    market_value_reporting: mv_rep,
                    weight_of_nav: if val.nav.abs() > 1e-12 {
                        mv_rep / val.nav.abs()
                    } else {
                        0.0
                    },
                    reason: vp
                        .risk_proxy_summary
                        .clone()
                        .unwrap_or_else(|| "Unmodeled or liability position".to_string()),
                });
            } else {
                for t in proxy_weights.keys() {
                    if t != CASH_TICKER {
                        all_modeled_tickers.insert(t.clone());
                    }
                }
            }

            sim_positions.push(SimulationPositionInput {
                position_id: vp.position_id.clone(),
                ticker: vp.ticker.clone(),
                name: vp.instrument_name.clone(),
                currency: ccy_up,
                market_value_reporting: mv_rep,
                is_cash_like: false,
                is_excluded,
                proxy_weights,
                currency_hedged_to: hedged_to,
                unhedged_proxies,
                tags: vp.tags.clone(),
            });
        }

        all_fx_currencies.extend(
            sim_positions
                .iter()
                .filter_map(SimulationPositionInput::fx_exposure_currency)
                .filter(|c| !c.is_empty() && c != "USD" && c != "JPY"),
        );

        // Prepare non-destructive What-If variant if hypothetical edits were requested.
        let mut what_if_variants = Vec::new();
        if !args.hypothetical_edits.is_empty() {
            // Fetch live/dated market prices for any share-edited tickers not already in the book!
            let missing_edit_tks: Vec<String> = args
                .hypothetical_edits
                .iter()
                .filter(|e| {
                    matches!(
                        e.action.trim().to_ascii_lowercase().as_str(),
                        "add_shares" | "remove_shares" | "set_shares"
                    )
                })
                .map(|e| e.ticker.trim().to_ascii_uppercase())
                .filter(|t| {
                    !t.is_empty() && t != CASH_TICKER && !price_by_ticker_rep.contains_key(t)
                })
                .collect();
            for tk in missing_edit_tks {
                // One share marked in the reporting currency carries the quote unit and FX.
                let one_share = IndexMap::from([(tk.clone(), 1.0)]);
                let marked = mark_book(
                    &one_share,
                    mkt.as_of_date,
                    &reporting_ccy,
                    state.deps.market.as_ref(),
                )
                .await
                .map_err(|e| {
                    ApiError::unprocessable(format!(
                        "Cannot evaluate the share edit for '{tk}': no market mark available on the simulation date ({e})"
                    ))
                })?;
                price_by_ticker_rep.insert(tk.clone(), marked.position_values[&tk]);
            }
            let fx_rates_to_reporting = fx_rates_for_cash_edits(
                &val.fx_rates_to_reporting,
                &args.hypothetical_edits,
                &reporting_ccy,
                mkt.as_of_date,
                state.deps.market.as_ref(),
            )
            .await?;
            let (after_positions, after_nav) = apply_hypothetical_edits_in_memory(
                &sim_positions,
                val.nav,
                &args.hypothetical_edits,
                &reporting_ccy,
                &fx_rates_to_reporting,
                &price_by_ticker_rep,
                &catalog,
            )?;
            for p in &after_positions {
                if !p.is_cash_like && !p.is_excluded {
                    for t in p.proxy_weights.keys() {
                        if t != CASH_TICKER {
                            all_modeled_tickers.insert(t.clone());
                        }
                    }
                }
                all_fx_currencies.extend(
                    p.fx_exposure_currency()
                        .filter(|c| c != "USD" && c != "JPY"),
                );
            }
            what_if_variants.push(WhatIfBookVariant {
                label: args
                    .hypothetical_label
                    .clone()
                    .unwrap_or_else(|| "Hypothetical Edit".to_string()),
                edits_applied: args.hypothetical_edits.clone(),
                after_nav_reporting: after_nav,
                after_positions,
            });
        }

        // Canonical holdings snapshot ID for reproducibility.
        let mut canonical_pos_parts: Vec<String> = sim_positions
            .iter()
            .map(|p| {
                format!(
                    "{}:{}:{}:{:.4}",
                    p.position_id, p.ticker, p.currency, p.market_value_reporting
                )
            })
            .collect();
        canonical_pos_parts.sort();
        let holdings_snapshot_id = deterministic_snapshot_id(
            "hsnap",
            &format!(
                "{}|{}|{}|{}",
                book_id,
                reporting_ccy,
                mkt.as_of_date,
                canonical_pos_parts.join(";")
            ),
        );

        let is_consolidated = matches!(
            resolved.scope_kind.as_str(),
            "group" | "dynamic_group" | "multi_portfolio" | "all_saved"
        ) || resolved.member_portfolio_ids.len() > 1;

        raw_books.push((
            book_id,
            val.scope_label,
            resolved.scope_kind,
            resolved.member_portfolio_ids,
            is_consolidated,
            val.nav,
            holdings_snapshot_id,
            stale_tickers,
            excluded_positions,
            sim_positions,
            what_if_variants,
        ));
    }

    // Batch-fetch weekly prices for ALL unique modeled tickers ONCE BEFORE the Monte Carlo loop!
    let ticker_vec: Vec<String> = all_modeled_tickers.into_iter().collect();
    let end_exclusive = Some(mkt.as_of_date + Duration::days(1));
    let (betas_rel, basis, residuals_weekly, ticker_stats, missing_history_map) = if ticker_vec
        .is_empty()
    {
        let basis =
            fit_equity_relative_basis(&mkt.factor_returns_weekly).map_err(map_free_engine_error)?;
        (
            BetaMatrix {
                tickers: Vec::new(),
                factors: mkt.factor_returns_weekly.columns.clone(),
                rows: Vec::new(),
            },
            basis,
            TimeSeriesMatrix::empty(),
            IndexMap::new(),
            HashMap::<String, MissingHistoryInfo>::new(),
        )
    } else {
        let prices = state
            .deps
            .market
            .fetch_weekly_prices(
                &ticker_vec,
                None,
                end_exclusive,
                Some(state.config.beta_lookback_weeks),
            )
            .await
            .map_err(map_free_engine_error)?;
        let local_rets = prices.pct_change_weekly();
        let usd_rets =
            convert_weekly_returns_to_usd(&local_rets, state.deps.market.as_ref(), end_exclusive)
                .await
                .map_err(map_free_engine_error)?;

        // Check per-ticker history depth so missing/short tickers are surfaced cleanly in
        // `missing_history_tickers` + `excluded_positions` rather than aborting the whole book!
        let factor_date_set: HashSet<NaiveDate> =
            mkt.factor_returns_weekly.dates.iter().copied().collect();
        let mut valid_tickers = Vec::new();
        let mut missing_map: HashMap<String, MissingHistoryInfo> = HashMap::new();
        for t in &ticker_vec {
            let obs = usd_rets
                .col_index(t)
                .map(|ci| {
                    usd_rets
                        .dates
                        .iter()
                        .zip(usd_rets.rows.iter())
                        .filter(|(d, r)| factor_date_set.contains(d) && r[ci].is_finite())
                        .count()
                })
                .unwrap_or(0);
            if obs >= MIN_REGRESSION_WEEKS {
                valid_tickers.push(t.clone());
            } else {
                missing_map.insert(
                        t.clone(),
                        MissingHistoryInfo {
                            ticker: t.clone(),
                            observed_weeks: obs,
                            required_weeks: MIN_REGRESSION_WEEKS,
                            reason: format!(
                                "Only {obs} aligned weekly return observations (minimum {MIN_REGRESSION_WEEKS} required for ridge factor calibration); excluded from modeled exposure."
                            ),
                        },
                    );
            }
        }

        let basis =
            fit_equity_relative_basis(&mkt.factor_returns_weekly).map_err(map_free_engine_error)?;
        if valid_tickers.is_empty() {
            (
                BetaMatrix {
                    tickers: Vec::new(),
                    factors: mkt.factor_returns_weekly.columns.clone(),
                    rows: Vec::new(),
                },
                basis,
                TimeSeriesMatrix::empty(),
                IndexMap::new(),
                missing_map,
            )
        } else {
            let rel_factors = basis.transform_returns(&mkt.factor_returns_weekly);
            let subset_rets = usd_rets.select_columns(&valid_tickers, false);
            let (betas, stats, resid) = estimate_betas_stats_and_residuals_tiered(
                &subset_rets,
                &rel_factors,
                state.config.ridge_alpha,
                MIN_REGRESSION_WEEKS,
            )
            .map_err(map_free_engine_error)?;
            (betas, basis, resid, stats, missing_map)
        }
    };

    // Optional aligned weekly FX log-returns (units-per-USD) for non-USD, non-JPY currencies.
    let fx_returns_weekly = if all_fx_currencies.is_empty() {
        None
    } else {
        fetch_fx_log_returns_units_per_usd(
            &all_fx_currencies,
            state.deps.market.as_ref(),
            end_exclusive,
            state.config.beta_lookback_weeks,
        )
        .await
    };

    // Finalize book inputs, moving positions with insufficient-history tickers into excluded_positions.
    let mut sim_books = Vec::with_capacity(raw_books.len());
    for (
        book_id,
        book_name,
        scope_kind,
        member_portfolio_ids,
        is_consolidated,
        nav_reporting,
        holdings_snapshot_id,
        stale_tickers,
        mut excluded_positions,
        mut sim_positions,
        mut what_if_variants,
    ) in raw_books
    {
        let mut book_missing = Vec::new();
        let mut seen_missing = HashSet::new();
        for p in &mut sim_positions {
            if p.is_cash_like || p.is_excluded {
                continue;
            }
            let missing_legs: Vec<String> = p
                .proxy_weights
                .keys()
                .filter(|t| missing_history_map.contains_key(*t))
                .cloned()
                .collect();
            if !missing_legs.is_empty() {
                for ml in &missing_legs {
                    if seen_missing.insert(ml.clone()) {
                        if let Some(info) = missing_history_map.get(ml) {
                            book_missing.push(info.clone());
                        }
                    }
                }
                p.is_excluded = true;
                excluded_positions.push(ExcludedExposureInfo {
                    position_id: p.position_id.clone(),
                    ticker: p.ticker.clone(),
                    name: p.name.clone(),
                    currency: p.currency.clone(),
                    market_value_reporting: p.market_value_reporting,
                    weight_of_nav: if nav_reporting.abs() > 1e-12 {
                        p.market_value_reporting / nav_reporting.abs()
                    } else {
                        0.0
                    },
                    reason: format!(
                        "Missing/short weekly history on {}",
                        missing_legs.join(", ")
                    ),
                });
            }
        }
        let mut what_if_excluded_tickers: Vec<String> = Vec::new();
        for v in &mut what_if_variants {
            for p in &mut v.after_positions {
                if !p.is_cash_like && !p.is_excluded {
                    let miss: Vec<String> = p
                        .proxy_weights
                        .keys()
                        .filter(|t| missing_history_map.contains_key(*t))
                        .cloned()
                        .collect();
                    if !miss.is_empty() {
                        p.is_excluded = true;
                        for ml in miss {
                            if !what_if_excluded_tickers.contains(&ml) {
                                what_if_excluded_tickers.push(ml);
                            }
                        }
                    }
                }
            }
        }

        let excluded_abs: f64 = excluded_positions
            .iter()
            .map(|e| e.market_value_reporting.abs())
            .sum();
        let gross_abs: f64 = sim_positions
            .iter()
            .map(|p| p.market_value_reporting.abs())
            .sum();
        let excluded_pct = if gross_abs > 1e-12 {
            (excluded_abs / gross_abs).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut warnings = Vec::new();
        if mkt.snapshot_summary.factor_history_weeks < RECOMMENDED_FHS_WEEKS {
            warnings.push(format!(
                "Factor history depth ({} weeks) is below recommended {} weeks.",
                mkt.snapshot_summary.factor_history_weeks, RECOMMENDED_FHS_WEEKS
            ));
        }
        if !stale_tickers.is_empty() {
            warnings.push(format!(
                "{} position(s) have stale or missing market marks.",
                stale_tickers.len()
            ));
        }
        if excluded_pct > 0.0 {
            warnings.push(format!(
                "{:.1}% of gross book exposure is excluded (unmodeled or insufficient history) and contributes 0 modeled stress return.",
                excluded_pct * 100.0
            ));
        }
        if !what_if_excluded_tickers.is_empty() {
            warnings.push(format!(
                "Hypothetical What-If ticker(s) {} have < {} weeks of return history and were excluded from simulated stress returns.",
                what_if_excluded_tickers.join(", "),
                MIN_REGRESSION_WEEKS
            ));
        }

        let dq = DataQualitySummary {
            as_of_date: mkt.snapshot_summary.market_as_of_date.clone(),
            latest_factor_date: mkt.snapshot_summary.latest_factor_date.clone(),
            factor_history_weeks: mkt.snapshot_summary.factor_history_weeks,
            stale_days: mkt.stale_days,
            is_stale: mkt.is_stale || !stale_tickers.is_empty(),
            modeled_exposure_pct: (1.0 - excluded_pct).clamp(0.0, 1.0),
            excluded_exposure_pct: excluded_pct,
            excluded_exposure_reporting: excluded_abs,
            stale_tickers,
            missing_history_tickers: book_missing,
            excluded_positions,
            warnings,
        };

        sim_books.push(SimulationBookInput {
            book_id,
            book_name,
            scope_kind,
            member_portfolio_ids,
            is_consolidated,
            nav_reporting,
            holdings_snapshot_id,
            data_quality: dq,
            positions: sim_positions,
            what_if_variants,
        });
    }

    // With nothing to simulate every loss would read as zero risk.
    let live = |positions: &[SimulationPositionInput]| {
        positions
            .iter()
            .any(|p| !p.is_excluded && p.market_value_reporting.abs() > 1e-12)
    };
    if !sim_books
        .iter()
        .any(|b| live(&b.positions) || b.what_if_variants.iter().any(|v| live(&v.after_positions)))
    {
        let excluded: Vec<&str> = sim_books
            .iter()
            .flat_map(|b| &b.data_quality.excluded_positions)
            .map(|p| p.ticker.as_str())
            .collect();
        return Err(ApiError::unprocessable(if excluded.is_empty() {
            "The selection holds no positions with a value, so there is nothing to simulate."
                .to_string()
        } else {
            format!(
                "None of the selected positions can be simulated (no risk model or too little price history): {}.",
                excluded.join(", ")
            )
        }));
    }

    // Filter selected scenarios from saved set (if any).
    let scenarios = if let Some(ref ss) = args.scenario_set {
        if args.selected_scenario_ids.is_empty() {
            ss.scenarios.clone()
        } else {
            let wanted: HashSet<&str> = args
                .selected_scenario_ids
                .iter()
                .map(String::as_str)
                .collect();
            let filtered: Vec<_> = ss
                .scenarios
                .iter()
                .filter(|s| wanted.contains(s.scenario_id.as_str()))
                .cloned()
                .collect();
            if filtered.is_empty() {
                return Err(ApiError::unprocessable(
                    "None of the requested selected_scenario_ids exist in the saved scenario set.",
                ));
            }
            filtered
        }
    } else {
        Vec::new()
    };

    let combined_holdings_id = deterministic_snapshot_id(
        "hbooks",
        &sim_books
            .iter()
            .map(|b| b.holdings_snapshot_id.as_str())
            .collect::<Vec<_>>()
            .join("|"),
    );

    let weights_str = args
        .scenario_weights
        .as_ref()
        .map(|m| serde_json::to_string(m).unwrap_or_default())
        .unwrap_or_default();
    let edits_str = serde_json::to_string(&args.hypothetical_edits).unwrap_or_default();
    let result_cache_key = deterministic_snapshot_id(
        "prun",
        &format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            owner_id,
            args.scenario_set
                .as_ref()
                .map(|s| s.id.as_str())
                .unwrap_or("baseline"),
            mkt.snapshot_summary.market_snapshot_id,
            combined_holdings_id,
            args.seed,
            args.num_paths,
            reporting_ccy,
            PREDICTIVE_STRESS_SAMPLER_VERSION,
            weights_str,
            edits_str
        ),
    );

    let run_settings = PredictiveRunSettings {
        horizon_weeks: args.horizon_weeks,
        num_paths: args.num_paths,
        batch_size: args.batch_size,
        seed: args.seed,
        seed_str: Some(args.seed.to_string()),
        reporting_currency: reporting_ccy.clone(),
        threshold_losses_pct: if args.threshold_losses_pct.is_empty() {
            vec![0.02, 0.05, 0.10, 0.20]
        } else {
            args.threshold_losses_pct.clone()
        },
        threshold_loss_reporting: args.threshold_loss_reporting,
        scenario_weights: args.scenario_weights.clone(),
        selected_scenario_ids: scenarios.iter().map(|s| s.scenario_id.clone()).collect(),
        allow_stale_replay: args.allow_stale_replay,
    };

    // Offload CPU-bound seeded Monte Carlo simulation onto Tokio blocking threadpool —
    // ZERO network calls inside the path loop!
    let as_of_date = mkt.as_of_date;
    let horizon_weeks = args.horizon_weeks;
    let factor_returns_owned = mkt.factor_returns_weekly;
    let seed = args.seed;
    let num_paths = args.num_paths;
    let batch_size = args.batch_size;
    let scenario_weights_owned = args.scenario_weights;
    let threshold_pcts = run_settings.threshold_losses_pct.clone();
    let threshold_rep = run_settings.threshold_loss_reporting;
    let rep_ccy_owned = reporting_ccy.clone();

    let _mc_permit = crate::state::mc_simulation_semaphore()
        .acquire()
        .await
        .map_err(|_| {
            ApiError::service_unavailable_uncoded("Simulation concurrency limiter closed.")
        })?;
    let sim_out = tokio::task::spawn_blocking(move || {
        let sim_in = PredictiveSimulationInput {
            as_of_date,
            horizon_weeks,
            reporting_currency: rep_ccy_owned,
            factor_returns_weekly: &factor_returns_owned,
            basis: &basis,
            betas_rel: &betas_rel,
            residuals_weekly: &residuals_weekly,
            ticker_stats: &ticker_stats,
            fx_returns_weekly: fx_returns_weekly.as_ref(),
            books: sim_books,
            scenarios,
            scenario_weights: scenario_weights_owned,
            seed,
            num_paths,
            batch_size,
            threshold_losses_pct: threshold_pcts,
            threshold_loss_reporting: threshold_rep,
        };
        run_predictive_stress_simulation(&sim_in)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Simulation task panicked: {e}")))?
    .map_err(map_free_engine_error)?;

    let runtime_ms = started.elapsed().as_millis() as u64;
    let run_id = format!("psrun_{}", Uuid::new_v4().simple());
    let created_at = Utc::now();

    let run_manifest = primary_val_manifest.map(|mut vm| {
        vm.effective_factor_date = Some(mkt.snapshot_summary.latest_factor_date.clone());
        vm.curated_snapshot_as_of = mkt.snapshot_summary.curated_snapshot_as_of.clone();
        vm.market_snapshot_id = Some(mkt.snapshot_summary.market_snapshot_id.clone());
        if let Some(ref pricing_d) = vm.effective_pricing_date {
            if pricing_d != &mkt.snapshot_summary.latest_factor_date {
                let note = format!(
                    "Weekly factor bar ({}) differs from daily MTM close ({}); both dates are preserved explicitly.",
                    mkt.snapshot_summary.latest_factor_date, pricing_d
                );
                if !vm.assumptions.iter().any(|a| a == &note) {
                    vm.assumptions.push(note);
                }
            }
        }
        vm
    });

    let mut record = PredictiveStressRunRecord {
        id: run_id.clone(),
        job_id: job_id.to_string(),
        owner_id: owner_id.to_string(),
        created_at,
        storage_version: Some(PREDICTIVE_RUN_STORAGE_VERSION),
        mode: args.mode,
        scenario_set_id: args.scenario_set.as_ref().map(|s| s.id.clone()),
        market_snapshot_id: mkt.snapshot_summary.market_snapshot_id.clone(),
        holdings_snapshot_id: combined_holdings_id,
        result_cache_key,
        market_as_of_date: mkt.snapshot_summary.market_as_of_date.clone(),
        horizon_weeks: args.horizon_weeks,
        model_id: args.scenario_set.as_ref().map(|s| s.model_id.clone()),
        prompt_version: args.scenario_set.as_ref().map(|s| s.prompt_version.clone()),
        sampler_version: PREDICTIVE_STRESS_SAMPLER_VERSION.to_string(),
        seed: args.seed,
        seed_str: Some(args.seed.to_string()),
        exact_replay_available: Some(true),
        integrity_warnings: Vec::new(),
        raw_preserved_fields: None,
        settings: run_settings,
        books: sim_out.books,
        books_overlap: sim_out.books_overlap,
        overlap_warning: sim_out.overlap_warning,
        deduplicated_consolidated_book: sim_out.deduplicated_consolidated_book,
        stale_data: any_stale,
        stale_warnings,
        reused_scenario_set: args.scenario_set.is_some(),
        paid_calls: 0,
        runtime_ms,
        peak_batch_memory_bytes: sim_out.peak_batch_memory_bytes,
        excluded_from_automated_optimization: true,
        disclaimer: PREDICTIVE_STRESS_DISCLAIMER.to_string(),
        run_manifest,
    };
    populate_v2_seed_metadata(&mut record);

    state
        .store
        .save_predictive_stress_run(&record)
        .await
        .map_err(map_store_error)?;

    // Record walk-forward forecast ledger entries for later realized-outcome backtesting,
    // strictly deduplicated by (book_id, forecast_date) so repeated runs never inflate sample size!
    let existing_forecasts = state
        .store
        .list_predictive_forecasts(owner_id, 250)
        .await
        .unwrap_or_default();
    let existing_keys: HashSet<(String, String)> = existing_forecasts
        .into_iter()
        .map(|f| (f.book_id, f.forecast_date))
        .collect();
    let target_end = (mkt.as_of_date + Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();
    for book in &record.books {
        if existing_keys.contains(&(book.book_id.clone(), record.market_as_of_date.clone())) {
            continue;
        }
        let f_rec = PredictiveForecastRecord {
            id: format!("psfc_{}", Uuid::new_v4().simple()),
            owner_id: owner_id.to_string(),
            run_id: record.id.clone(),
            scenario_set_id: record.scenario_set_id.clone(),
            book_id: book.book_id.clone(),
            book_name: book.book_name.clone(),
            forecast_date: record.market_as_of_date.clone(),
            target_end_date: target_end.clone(),
            horizon_weeks: record.horizon_weeks,
            reporting_currency: book.reporting_currency.clone(),
            baseline_var_95_pct: book.baseline.var_95_pct,
            baseline_var_99_pct: book.baseline.var_99_pct,
            baseline_es_95_pct: book.baseline.es_95_pct,
            baseline_es_99_pct: book.baseline.es_99_pct,
            realized_loss_pct: None,
            realized_recorded_at: None,
            breach_95: None,
            breach_99: None,
            created_at,
        };
        let _ = state.store.save_predictive_forecast(&f_rec).await;
    }

    Ok(record)
}

async fn fetch_fx_log_returns_units_per_usd(
    currencies: &BTreeSet<String>,
    market: &dyn nami_core::traits::MarketDataProvider,
    end: Option<NaiveDate>,
    lookback_weeks: usize,
) -> Option<TimeSeriesMatrix> {
    let mut pairs: BTreeMap<String, (&'static str, bool)> = BTreeMap::new();
    let mut symbols: Vec<String> = Vec::new();
    for ccy in currencies {
        if let Ok(pair) = fx_pair_for_currency(ccy) {
            symbols.push(pair.0.to_string());
            pairs.insert(ccy.clone(), pair);
        }
    }
    if symbols.is_empty() {
        return None;
    }
    let prices = market
        .fetch_weekly_prices(&symbols, None, end, Some(lookback_weeks))
        .await
        .inspect_err(|err| tracing::warn!("Weekly exchange-rate history unavailable: {err}"))
        .ok()?;
    if prices.n_rows() < 2 {
        return None;
    }
    let mut out_cols: Vec<String> = Vec::new();
    let mut col_series: Vec<Vec<f64>> = Vec::new();
    for (ccy, (sym, invert)) in &pairs {
        let Some(vals) = prices.col_values(sym) else {
            continue;
        };
        // Convert to units_per_USD: if invert == true (e.g. USDSGD=X), raw px IS units per USD.
        // If invert == false (e.g. EURUSD=X = USD per EUR), units_per_USD = 1 / px.
        let mut log_rets = Vec::with_capacity(prices.n_rows() - 1);
        for i in 1..prices.n_rows() {
            let p0 = vals[i - 1];
            let p1 = vals[i];
            let lr = if p0.is_finite() && p1.is_finite() && p0 > 0.0 && p1 > 0.0 {
                let raw_lr = (p1 / p0).ln();
                if *invert {
                    raw_lr
                } else {
                    -raw_lr
                }
            } else {
                f64::NAN
            };
            log_rets.push(lr);
        }
        out_cols.push(ccy.clone());
        col_series.push(log_rets);
    }
    if out_cols.is_empty() {
        return None;
    }
    let n_r = prices.n_rows() - 1;
    let mut rows = vec![vec![f64::NAN; out_cols.len()]; n_r];
    for (ci, series) in col_series.iter().enumerate() {
        for (ri, &v) in series.iter().enumerate() {
            rows[ri][ci] = v;
        }
    }
    Some(TimeSeriesMatrix {
        dates: prices.dates[1..].to_vec(),
        columns: out_cols,
        rows,
    })
}

// ============================================================================
// Read-Only History, Exports, Job Status & Forecast Ledger (Zero AI Calls!)
// ============================================================================

pub async fn list_scenario_sets(
    state: &AppState,
    owner_id: &str,
    limit: usize,
) -> std::result::Result<Vec<PredictiveScenarioSetRecord>, ApiError> {
    require_feature_enabled(state)?;
    let list = state
        .store
        .list_predictive_scenario_sets(owner_id, limit.clamp(1, 100))
        .await
        .map_err(map_store_error)?;
    Ok(list
        .into_iter()
        .map(|r| annotate_scenario_set_staleness(state, r))
        .collect())
}

pub async fn get_scenario_set(
    state: &AppState,
    owner_id: &str,
    id: &str,
) -> std::result::Result<PredictiveScenarioSetRecord, ApiError> {
    require_feature_enabled(state)?;
    let rec = state
        .store
        .get_predictive_scenario_set(id, owner_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Scenario set '{id}' not found.")))?;
    Ok(annotate_scenario_set_staleness(state, rec))
}

pub async fn delete_scenario_set(
    state: &AppState,
    owner_id: &str,
    id: &str,
    ctx: Option<&RequestContext>,
) -> std::result::Result<(), ApiError> {
    require_feature_enabled(state)?;
    let deleted = state
        .store
        .delete_predictive_scenario_set(id, owner_id)
        .await
        .map_err(map_store_error)?;
    if !deleted {
        return Err(ApiError::not_found(format!(
            "Scenario set '{id}' not found."
        )));
    }
    state
        .audit(
            "predictive_stress.delete_scenario_set",
            "predictive_scenario_set",
            Some(id.to_string()),
            ctx,
        )
        .await;
    Ok(())
}

pub async fn list_runs(
    state: &AppState,
    owner_id: &str,
    limit: usize,
) -> std::result::Result<Vec<PredictiveStressRunRecord>, ApiError> {
    require_feature_enabled(state)?;
    state
        .store
        .list_predictive_stress_runs(owner_id, limit.clamp(1, 100))
        .await
        .map_err(map_store_error)
}

pub async fn list_runs_with_diagnostics(
    state: &AppState,
    owner_id: &str,
    limit: usize,
) -> std::result::Result<PredictiveRunHistoryReport, ApiError> {
    require_feature_enabled(state)?;
    state
        .store
        .list_predictive_stress_runs_with_diagnostics(owner_id, limit.clamp(1, 100))
        .await
        .map_err(map_store_error)
}

/// Reversible, idempotent offline repair for persisted predictive stress runs.
///
/// - When `dry_run == true`, makes ZERO writes and reports exact counts of already-v2,
///   losslessly upgradeable, unrecoverable-float, and structurally malformed docs.
/// - When `dry_run == false`, snapshots every modified document's exact raw JSON into a
///   persisted `PredictiveRunRepairBackup` before upgrading lossless docs to `v2` (`seed_str`
///   and `__nami_u64`) and tagging unrecoverable-float docs explicitly WITHOUT fabricating fake
///   exact seeds. Running a second time is strictly idempotent (`upgraded_lossless == 0`).
pub async fn repair_runs(
    state: &AppState,
    owner_id: &str,
    dry_run: bool,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PredictiveRunRepairReport, ApiError> {
    require_feature_enabled(state)?;
    let raw_docs = state
        .store
        .list_raw_predictive_stress_run_docs(owner_id)
        .await
        .map_err(map_store_error)?;

    let mut report = PredictiveRunRepairReport {
        dry_run,
        backup_id: None,
        scanned: raw_docs.len(),
        already_v2: 0,
        upgraded_lossless: 0,
        flagged_unrecoverable: 0,
        malformed_unrepairable: 0,
        items: Vec::with_capacity(raw_docs.len()),
    };

    let mut original_backup_docs: IndexMap<String, Value> = IndexMap::new();
    let mut updates: Vec<(String, PredictiveStressRunRecord)> = Vec::new();

    for (id, raw_doc) in raw_docs {
        let already_v2_ver = raw_doc
            .get("storage_version")
            .and_then(Value::as_u64)
            .is_some_and(|v| v >= PREDICTIVE_RUN_STORAGE_VERSION as u64);
        match decode_predictive_run_json(raw_doc.clone()) {
            Ok(mut decoded) => {
                let is_unrec = decoded.exact_replay_available == Some(false);
                if already_v2_ver && !is_unrec {
                    report.already_v2 += 1;
                    report.items.push(PredictiveRunRepairItem {
                        id,
                        status: "already_v2".to_string(),
                        detail: "Already stored in lossless v2 format.".to_string(),
                        affected_fields: Vec::new(),
                    });
                } else if already_v2_ver && is_unrec {
                    // Already flagged as unrecoverable in v2 -> idempotent no-op.
                    report.already_v2 += 1;
                    report.items.push(PredictiveRunRepairItem {
                        id,
                        status: "already_v2".to_string(),
                        detail:
                            "Unrecoverable legacy float seed already preserved and flagged in v2."
                                .to_string(),
                        affected_fields: decoded
                            .raw_preserved_fields
                            .as_ref()
                            .and_then(Value::as_object)
                            .map(|m| m.keys().cloned().collect())
                            .unwrap_or_default(),
                    });
                } else {
                    populate_v2_seed_metadata(&mut decoded);
                    if is_unrec {
                        report.flagged_unrecoverable += 1;
                        let fields: Vec<String> = decoded
                            .raw_preserved_fields
                            .as_ref()
                            .and_then(Value::as_object)
                            .map(|m| m.keys().cloned().collect())
                            .unwrap_or_default();
                        report.items.push(PredictiveRunRepairItem {
                            id: id.clone(),
                            status: "flagged_unrecoverable".to_string(),
                            detail: "Preserved original rounded float seed and marked exact replay unavailable without fabricating a u64.".to_string(),
                            affected_fields: fields,
                        });
                    } else {
                        report.upgraded_lossless += 1;
                        report.items.push(PredictiveRunRepairItem {
                            id: id.clone(),
                            status: "upgraded_lossless".to_string(),
                            detail: "Losslessly upgraded to v2 exact decimal seed_str + __nami_u64 encoding.".to_string(),
                            affected_fields: vec!["seed_str".to_string()],
                        });
                    }
                    original_backup_docs.insert(id.clone(), raw_doc);
                    updates.push((id, decoded));
                }
            }
            Err(damaged) => {
                report.malformed_unrepairable += 1;
                report.items.push(PredictiveRunRepairItem {
                    id,
                    status: "malformed_unrepairable".to_string(),
                    detail: damaged.reason,
                    affected_fields: damaged.affected_fields,
                });
            }
        }
    }

    if !dry_run && !updates.is_empty() {
        let backup_id = format!("psrep_{}", Uuid::new_v4().simple());
        let backup = PredictiveRunRepairBackup {
            backup_id: backup_id.clone(),
            owner_id: owner_id.to_string(),
            created_at: Utc::now(),
            original_docs: original_backup_docs,
        };
        state
            .store
            .save_predictive_run_repair_backup(&backup)
            .await
            .map_err(map_store_error)?;
        for (_id, rec) in updates {
            state
                .store
                .save_predictive_stress_run(&rec)
                .await
                .map_err(map_store_error)?;
        }
        report.backup_id = Some(backup_id.clone());
        state
            .audit(
                "predictive_stress.repair_runs",
                "predictive_stress_run",
                Some(backup_id),
                ctx,
            )
            .await;
    }

    Ok(report)
}

/// Revert a previous non-dry-run predictive stress repair from its persisted raw backup.
pub async fn revert_run_repair(
    state: &AppState,
    owner_id: &str,
    backup_id: &str,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PredictiveRunRepairReport, ApiError> {
    require_feature_enabled(state)?;
    let backup = state
        .store
        .get_predictive_run_repair_backup(backup_id, owner_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Predictive repair backup '{backup_id}' not found."))
        })?;
    let mut items = Vec::with_capacity(backup.original_docs.len());
    for (id, raw_doc) in &backup.original_docs {
        state
            .store
            .put_raw_predictive_stress_run_doc(id, raw_doc)
            .await
            .map_err(map_store_error)?;
        items.push(PredictiveRunRepairItem {
            id: id.clone(),
            status: "reverted".to_string(),
            detail: format!("Restored original raw document from backup '{backup_id}'."),
            affected_fields: Vec::new(),
        });
    }
    state
        .audit(
            "predictive_stress.revert_repair",
            "predictive_stress_run",
            Some(backup_id.to_string()),
            ctx,
        )
        .await;
    Ok(PredictiveRunRepairReport {
        dry_run: false,
        backup_id: Some(backup_id.to_string()),
        scanned: items.len(),
        already_v2: 0,
        upgraded_lossless: 0,
        flagged_unrecoverable: 0,
        malformed_unrepairable: 0,
        items,
    })
}

pub async fn get_run(
    state: &AppState,
    owner_id: &str,
    id: &str,
) -> std::result::Result<PredictiveStressRunRecord, ApiError> {
    require_feature_enabled(state)?;
    state
        .store
        .get_predictive_stress_run(id, owner_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Predictive stress run '{id}' not found.")))
}

pub fn get_job_status(
    state: &AppState,
    owner_id: &str,
    job_id: &str,
) -> std::result::Result<PredictiveJobStatusRecord, ApiError> {
    require_feature_enabled(state)?;
    state
        .get_predictive_job(job_id, owner_id)
        .ok_or_else(|| ApiError::not_found(format!("Predictive stress job '{job_id}' not found.")))
}

pub async fn list_forecasts_and_validation(
    state: &AppState,
    owner_id: &str,
    limit: usize,
) -> std::result::Result<ForecastsOverviewResponse, ApiError> {
    require_feature_enabled(state)?;
    let forecasts = state
        .store
        .list_predictive_forecasts(owner_id, limit.clamp(1, 250))
        .await
        .map_err(map_store_error)?;
    let summary = compute_forecast_validation_summary(&forecasts);
    Ok(ForecastsOverviewResponse { summary, forecasts })
}

pub async fn record_forecast_outcome(
    state: &AppState,
    owner_id: &str,
    input: &RecordForecastOutcomeInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<ForecastsOverviewResponse, ApiError> {
    require_feature_enabled(state)?;
    if !input.realized_loss_pct.is_finite() || input.realized_loss_pct.abs() > 10.0 {
        return Err(ApiError::unprocessable(
            "realized_loss_pct must be a finite decimal loss within [-10.0, 10.0].",
        ));
    }
    // Enforce walk-forward integrity: refuse premature outcomes before target_end_date
    // and refuse silent overwrite of an already-recorded realization.
    let existing_list = state
        .store
        .list_predictive_forecasts(owner_id, 250)
        .await
        .map_err(map_store_error)?;
    let target_rec = existing_list
        .into_iter()
        .find(|f| f.id == input.forecast_id)
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Forecast record '{}' not found for current owner.",
                input.forecast_id
            ))
        })?;
    if target_rec.realized_loss_pct.is_some() {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "outcome_already_recorded",
            format!(
                "Forecast '{}' already has a recorded realized outcome; walk-forward ledger entries are immutable once settled.",
                input.forecast_id
            ),
        ));
    }
    if let Ok(target_end) = NaiveDate::parse_from_str(&target_rec.target_end_date, "%Y-%m-%d") {
        let latest = latest_market_date();
        if target_end > latest {
            return Err(ApiError::unprocessable(format!(
                "Cannot record realized outcome before forecast window ends ({target_end}; latest closed market date is {latest})."
            )));
        }
    }
    let updated = state
        .store
        .update_predictive_forecast_outcome(&input.forecast_id, owner_id, input.realized_loss_pct)
        .await
        .map_err(map_store_error)?;
    if updated.is_none() {
        return Err(ApiError::not_found(format!(
            "Forecast record '{}' not found for current owner.",
            input.forecast_id
        )));
    }
    state
        .audit(
            "predictive_stress.record_outcome",
            "predictive_forecast",
            Some(input.forecast_id.clone()),
            ctx,
        )
        .await;
    list_forecasts_and_validation(state, owner_id, 250).await
}

fn csv_cell(raw: &str) -> String {
    let trimmed = raw.trim_start();
    let needs_guard = trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let safe = if needs_guard {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Export an owner-scoped run as formula-injection-protected UTF-8 CSV or structured JSON.
pub async fn export_run_csv(
    state: &AppState,
    owner_id: &str,
    run_id: &str,
) -> std::result::Result<String, ApiError> {
    let run = get_run(state, owner_id, run_id).await?;
    let mut lines = Vec::new();
    lines.push(
        "run_id,mode,market_as_of_date,seed_exact,num_paths,book_name,currency,metric_kind,label,is_predictive_var,var_95_pct,var_95_reporting,es_95_pct,es_95_reporting,var_99_pct,var_99_reporting,es_99_pct,es_99_reporting,rep_tail_path_index,rep_tail_seed_exact,rep_tail_replay_exact,rep_tail_raw_unrecoverable_seed"
            .to_string(),
    );
    let run_seed_exact = run.seed_str.clone().unwrap_or_else(|| run.seed.to_string());
    let push_row = |lines: &mut Vec<String>,
                    book_name: &str,
                    ccy: &str,
                    m: &nami_core::predictive_stress::DistributionRiskMetrics| {
        let rp = &m.representative_tail_path;
        let rp_exact = rp.replay_exact.unwrap_or(true);
        let rp_seed_exact = if rp_exact {
            rp.seed_str.clone().unwrap_or_else(|| rp.seed.to_string())
        } else {
            String::new()
        };
        let rp_raw_unrec = rp.raw_unrecoverable_seed.as_deref().unwrap_or("");
        lines.push(format!(
            "{},{:?},{},{},{},{},{},{},{},{},{:.6},{:.2},{:.6},{:.2},{:.6},{:.2},{:.6},{:.2},{},{},{},{}",
            csv_cell(&run.id),
            run.mode,
            csv_cell(&run.market_as_of_date),
            csv_cell(&run_seed_exact),
            m.num_paths,
            csv_cell(book_name),
            csv_cell(ccy),
            csv_cell(&m.metric_kind),
            csv_cell(&m.label),
            m.is_predictive_var,
            m.var_95_pct,
            m.var_95_reporting,
            m.es_95_pct,
            m.es_95_reporting,
            m.var_99_pct,
            m.var_99_reporting,
            m.es_99_pct,
            m.es_99_reporting,
            rp.path_index,
            csv_cell(&rp_seed_exact),
            rp_exact,
            csv_cell(rp_raw_unrec),
        ));
    };
    for book in &run.books {
        push_row(
            &mut lines,
            &book.book_name,
            &book.reporting_currency,
            &book.baseline,
        );
        for sc in &book.conditional_scenarios {
            push_row(&mut lines, &book.book_name, &book.reporting_currency, sc);
        }
        if let Some(ref mix) = book.weighted_mixture {
            push_row(&mut lines, &book.book_name, &book.reporting_currency, mix);
        }
    }
    Ok(format!("\u{FEFF}{}\n", lines.join("\n")))
}

/// Summary status & budget readout (read-only, zero AI calls).
pub async fn get_feature_status_and_budget(
    state: &AppState,
    owner_id: &str,
) -> std::result::Result<Value, ApiError> {
    require_feature_enabled(state)?;
    let month_key = nami_core::predictive_stress::utc_month_key(Utc::now());
    let day_key = nami_llm::today_key();
    let monthly = state
        .store
        .get_predictive_stress_usage(&month_key, owner_id)
        .await
        .map_err(map_store_error)?;
    let daily = state
        .store
        .usage_daily(&day_key)
        .await
        .map_err(map_store_error)?;
    let monthly_remaining = (state.config.predictive_stress_monthly_cap_usd
        - (monthly.spent_usd + monthly.reserved_usd))
        .max(0.0);
    let daily_remaining =
        (state.config.daily_llm_cost_cap_usd - (daily.spent + daily.reserved)).max(0.0);
    Ok(json!({
        "enabled": state.config.predictive_stress_enabled,
        "owner_id": owner_id,
        "horizon_weeks": PREDICTIVE_STRESS_DEFAULT_HORIZON_WEEKS,
        "sampler_version": PREDICTIVE_STRESS_SAMPLER_VERSION,
        "prompt_version": nami_core::predictive_stress::PREDICTIVE_STRESS_PROMPT_VERSION,
        "model_id": state.config.vertex_model_id,
        "search_allowed": state.config.predictive_stress_allow_search,
        "max_attempts_per_refresh": state.config.predictive_stress_max_attempts,
        "max_refresh_usd": state.config.predictive_stress_max_refresh_usd,
        "monthly_cap_usd": state.config.predictive_stress_monthly_cap_usd,
        "month_key": month_key,
        "monthly_refreshes": monthly.refreshes,
        "monthly_calls": monthly.calls,
        "monthly_tokens_in": monthly.tokens_in,
        "monthly_tokens_out": monthly.tokens_out,
        "monthly_spent_usd": monthly.spent_usd,
        "monthly_reserved_usd": monthly.reserved_usd,
        "monthly_remaining_usd": monthly_remaining,
        "daily_cap_usd": state.config.daily_llm_cost_cap_usd,
        "daily_remaining_usd": daily_remaining,
        "excluded_from_automated_optimization": true,
        "disclaimer": PREDICTIVE_STRESS_DISCLAIMER,
    }))
}
