//! Phase 73: Shared Interactive Portfolio Analysis service powering BOTH `/api/analysis/*`
//! HTTP routes and the 6 cohesive MCP tools (`ask_analysis`, `visualize_analysis`,
//! `review_analysis`, `rerun_analysis`, `get_analysis`, `compare_analyses`).
//!
//! Zero second pricing engine: every valuation, stress P&L, structural risk contribution,
//! two-factor sensitivity grid, and constrained optimization delegates directly to Nami's
//! single authoritative `nami-math` / `nami-data` / `nami-llm` / `wealth_service` engines.

use std::collections::HashMap;

use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartSpec, AnalysisChartType, AnalysisComparisonResponse,
    AnalysisCostQuote, AnalysisKind, AnalysisOperationKind, AnalysisReviewRecord,
    AnalysisRunRecord, AnalysisThreadRecord, AnalysisTurn, AskAnalysisResponse, AssumptionDiffRow,
    ChartDataPoint, ChartProvenance, ChartSeries, ClarificationOption, ClarificationPrompt,
    ComparisonThresholdRule, FxLegMetadata, FxSnapshotMetadata, MultiMarketPredictedVsActualRow,
    PersistedComparisonView, PositionSizingRequest, ReplayVerificationResult, ScatterPoint,
    SelectionContext, SensitivityHeatmapCell, SensitivityHeatmapGrid, SizingExecutionProvenance,
    SizingPreviewRecord, ThresholdRuleMutation, TraceableCalculationRow, TraceableFact,
    WaterfallBarPoint, ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::{Portfolio, CASH_USD_TICKER};
use nami_core::schemas::{OptimizationBookMode, OptimizationGoal, PortfolioOptimizeRequest};
use nami_core::universe::{factor_by_name, FactorReturnUnit};
use nami_core::wealth::{
    AssetClass, PositionInputMode, PositionRecord, RiskAnalyticsResponse, ShareRoundingMode,
    UnifiedPortfolioSelector, ValuationMethod,
};
use nami_core::NAMI_ENGINE_VERSION;
use nami_data::fetch_fx_to_usd;
use nami_data::fx::SUPPORTED_CURRENCIES;
use nami_llm::{
    build_redacted_review_context, compute_book_risk_analytics, estimate_review_cost,
    evaluate_shocks_for_portfolio, evaluate_two_factor_grid_for_portfolio,
    execute_gemini_assumption_review, merge_review_locks, run_deterministic_diagnostics,
    ExecuteReviewRequest,
};

use crate::analysis_compare::{
    compute_comparison_set, compute_ordered_comparison, explain_comparison_mark,
    explain_single_run_ranked, CompareRequestOptions,
};
use crate::analysis_matrix::{
    apply_threshold_mutation, build_matched_matrix, convert_amount_via_run_fx,
    holdings_economically_equal, run_explicit_fee_in_ccy, run_nav_in_ccy, run_net_pnl_pct_and_rep,
    run_total_pnl, shocks_economically_equal,
};
use crate::analysis_nl::{
    detect_language, parse_analysis_prompt, resolve_canonical_scenario_match, ScenarioMatch,
};
use crate::analysis_sizing::compute_account_plan_digest;
use crate::errors::{map_free_engine_error, map_run_error, map_store_error, ApiError};
use crate::state::AppState;
use crate::wealth_service::{
    compute_selector_performance, evaluate_selector_mtm, risk_portfolio_from_valuation,
    run_wealth_optimization_sync,
};

pub const DEFAULT_ANALYSIS_OWNER: &str = "admin";
const ANALYSIS_RUN_TTL_DAYS: i64 = 90;

/// Built-in deterministic macro stress presets strictly using canonical 28-factor registry keys
/// and word-boundary canonical scenario resolution so substrings (e.g. "rate" in "curated")
/// can NEVER trigger the wrong scenario.
pub fn preset_stress_shocks(
    key_or_text: &str,
) -> (&'static str, &'static str, IndexMap<String, f64>) {
    let canonical = match resolve_canonical_scenario_match(key_or_text) {
        ScenarioMatch::Exact(k) => k,
        ScenarioMatch::Ambiguous(cands) => {
            cands.first().map(|(k, _)| *k).unwrap_or("ai_capex_unwind")
        }
        ScenarioMatch::None => "ai_capex_unwind",
    };
    let mut shocks = IndexMap::new();
    match canonical {
        "yen_carry_unwind" => {
            shocks.insert("USDJPY".to_string(), (0.92_f64).ln());
            shocks.insert("EWJ".to_string(), -0.09);
            shocks.insert("EFA".to_string(), -0.055);
            shocks.insert("SPY".to_string(), -0.05);
            shocks.insert("XLK".to_string(), -0.08);
            shocks.insert("MTUM".to_string(), -0.09);
            shocks.insert("VIX".to_string(), (1.55_f64).ln());
            shocks.insert("TNX".to_string(), -0.0020);
            ("yen_carry_unwind", "Yen Carry Unwind", shocks)
        }
        "rates_inflation_shock" => {
            shocks.insert("TNX".to_string(), 0.0075);
            shocks.insert("SHY".to_string(), -0.012);
            shocks.insert("SPY".to_string(), -0.08);
            shocks.insert("XLK".to_string(), -0.12);
            shocks.insert("XLRE".to_string(), -0.11);
            shocks.insert("HYG".to_string(), -0.055);
            shocks.insert("OIL".to_string(), (1.15_f64).ln());
            shocks.insert("VIX".to_string(), (1.45_f64).ln());
            (
                "rates_inflation_shock",
                "US Rates & Inflation Shock",
                shocks,
            )
        }
        "global_recession" => {
            shocks.insert("SPY".to_string(), -0.16);
            shocks.insert("ACWI".to_string(), -0.15);
            shocks.insert("HYG".to_string(), -0.09);
            shocks.insert("XLF".to_string(), -0.18);
            shocks.insert("XLI".to_string(), -0.16);
            shocks.insert("OIL".to_string(), (0.78_f64).ln());
            shocks.insert("TNX".to_string(), -0.0065);
            shocks.insert("VIX".to_string(), (1.85_f64).ln());
            (
                "global_recession",
                "Global Recession & Credit Stress",
                shocks,
            )
        }
        "oil_energy_shock" => {
            shocks.insert("OIL".to_string(), (1.25_f64).ln());
            shocks.insert("XLE".to_string(), 0.09);
            shocks.insert("SPY".to_string(), -0.07);
            shocks.insert("ACWI".to_string(), -0.075);
            shocks.insert("XLY".to_string(), -0.10);
            shocks.insert("XLI".to_string(), -0.085);
            shocks.insert("TNX".to_string(), 0.0040);
            shocks.insert("VIX".to_string(), (1.40_f64).ln());
            ("oil_energy_shock", "Oil & Energy Supply Shock", shocks)
        }
        _ => {
            shocks.insert("SPY".to_string(), -0.10);
            shocks.insert("XLK".to_string(), -0.18);
            shocks.insert("MTUM".to_string(), -0.15);
            shocks.insert("XLC".to_string(), -0.11);
            shocks.insert("ACWI".to_string(), -0.09);
            shocks.insert("TNX".to_string(), -0.0020);
            shocks.insert("USDJPY".to_string(), (0.98_f64).ln());
            shocks.insert("VIX".to_string(), (1.50_f64).ln());
            ("ai_capex_unwind", "AI Capex Unwind", shocks)
        }
    }
}

pub(crate) fn format_factor_val(factor: &str, value: f64) -> String {
    let unit = factor_by_name(factor)
        .map(|f| f.unit)
        .unwrap_or(FactorReturnUnit::SimpleReturn);
    match unit {
        FactorReturnUnit::YieldChange => format!("{:+.0} bp", value * 10_000.0),
        FactorReturnUnit::LogReturn => {
            let pct = (value.exp() - 1.0) * 100.0;
            format!("{pct:+.1}% (ln {value:+.4})")
        }
        FactorReturnUnit::SimpleReturn => format!("{:+.1}%", value * 100.0),
    }
}

pub(crate) fn format_money(val: f64, ccy: &str) -> String {
    let sym = match ccy {
        "JPY" => "¥",
        "SGD" => "S$",
        "HKD" => "HK$",
        "EUR" => "€",
        "GBP" => "£",
        "CAD" => "C$",
        "AUD" => "A$",
        "CHF" => "CHF ",
        _ => "$",
    };
    let abs = val.abs();
    if ccy == "JPY" {
        let rounded = abs.round() as i64;
        let sign = if rounded > 0 && val < 0.0 { "-" } else { "" };
        format!("{sign}{sym}{}", format_commas_int(rounded))
    } else {
        let cents = (abs * 100.0).round() as i64;
        let sign = if cents > 0 && val < 0.0 { "-" } else { "" };
        format!(
            "{sign}{sym}{}.{:02}",
            format_commas_int(cents / 100),
            (cents % 100).abs()
        )
    }
}

pub(crate) fn format_signed_money(val: f64, ccy: &str) -> String {
    let is_zero = if ccy == "JPY" {
        (val.abs().round() as i64) == 0
    } else {
        ((val.abs() * 100.0).round() as i64) == 0
    };
    if is_zero {
        format_money(0.0, ccy)
    } else if val > 0.0 {
        format!("+{}", format_money(val, ccy))
    } else {
        format_money(val, ccy)
    }
}

#[allow(clippy::manual_is_multiple_of)]
fn format_commas_int(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn make_opaque_id(prefix: &str, seed_material: &str) -> String {
    let raw = format!(
        "{seed_material}|{}|{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0),
        uuid::Uuid::new_v4()
    );
    format!("{prefix}_{}", nami_core::hashing::sha256_hex_16(&raw))
}

pub fn compute_input_pin_hash(
    holdings: &IndexMap<String, f64>,
    shocks: &IndexMap<String, f64>,
    pricing_date: Option<&str>,
    factor_date: Option<&str>,
    reporting_currency: &str,
    analysis_kind: AnalysisKind,
) -> String {
    let mut raw = format!(
        "{NAMI_ENGINE_VERSION}|{analysis_kind:?}|{reporting_currency}|{}|{}",
        pricing_date.unwrap_or("none"),
        factor_date.unwrap_or("none")
    );
    let mut h_keys: Vec<&String> = holdings.keys().collect();
    h_keys.sort();
    for k in h_keys {
        raw.push_str(&format!("|H:{k}={:.8}", holdings[k]));
    }
    let mut s_keys: Vec<&String> = shocks.keys().collect();
    s_keys.sort();
    for k in s_keys {
        raw.push_str(&format!("|S:{k}={:.8}", shocks[k]));
    }
    nami_core::hashing::sha256_hex_16(&raw)
}

/// Translate an amount from `run.reporting_currency` to `target_ccy` using ONLY the run's
/// pinned `fx_rates_to_reporting` (or 1.0 if identical) so presentation switches NEVER
/// silently reprice holdings or mutate the stored run.
pub fn translate_run_amount(
    run: &AnalysisRunRecord,
    amount_in_run_ccy: f64,
    target_ccy: &str,
) -> Option<(f64, String, bool)> {
    let base = run.reporting_currency.to_ascii_uppercase();
    let tgt = target_ccy.trim().to_ascii_uppercase();
    if tgt.is_empty() || tgt == base {
        return Some((amount_in_run_ccy, base, false));
    }
    // `fx_rates_to_reporting` maps each currency `X -> units_of_base_per_1_X`
    // (i.e. `amount_in_X * rate[X] = amount_in_base`).
    // Therefore `amount_in_tgt = amount_in_base / rate[tgt]`.
    if let Some(&base_per_tgt) = run.fx_rates_to_reporting.get(&tgt) {
        if base_per_tgt.is_finite() && base_per_tgt > 0.0 {
            return Some((amount_in_run_ccy / base_per_tgt, tgt, true));
        }
    }
    // Fallback via USD pivot if both USD and target are present
    if let (Some(&base_per_usd), Some(&tgt_per_usd)) = (
        run.fx_rates_to_reporting.get("USD"),
        run.fx_rates_to_reporting.get(&format!("USD_TO_{tgt}")),
    ) {
        if base_per_usd > 0.0 && tgt_per_usd > 0.0 {
            return Some(((amount_in_run_ccy / base_per_usd) * tgt_per_usd, tgt, true));
        }
    }
    None
}

/// Single authoritative dated FX resolver for all 9 supported currencies (`USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF`).
///
/// Resolves every leg from the exact same dated `MarketDataProvider` snapshot (matching MTM valuation),
/// preserves full precision internally, records complete provenance (`FxSnapshotMetadata`), and NEVER
/// silently substitutes hardcoded approximate sample rates (`150/1.35 = 111.1111`).
pub async fn resolve_dated_fx_snapshot(
    state: &AppState,
    rep_ccy: &str,
    as_of_date: Option<NaiveDate>,
    val_fx_to_rep: Option<&IndexMap<String, f64>>,
    val_fx_dates: Option<&IndexMap<String, String>>,
) -> (IndexMap<String, f64>, FxSnapshotMetadata, Option<String>) {
    let rep = rep_ccy.trim().to_ascii_uppercase();
    let target_day = as_of_date.unwrap_or_else(latest_market_date);
    let non_usd: Vec<String> = SUPPORTED_CURRENCIES
        .iter()
        .copied()
        .filter(|c| *c != "USD")
        .map(str::to_string)
        .collect();

    let fetched: IndexMap<String, (f64, NaiveDate)> =
        match fetch_fx_to_usd(&non_usd, target_day, state.deps.market.as_ref()).await {
            Ok(map) => map,
            Err(_) => {
                let mut partial = IndexMap::new();
                for c in &non_usd {
                    if let Ok(single) = fetch_fx_to_usd(
                        std::slice::from_ref(c),
                        target_day,
                        state.deps.market.as_ref(),
                    )
                    .await
                    {
                        if let Some(&entry) = single.get(c) {
                            partial.insert(c.clone(), entry);
                        }
                    }
                }
                partial
            }
        };

    let mut usd_per: IndexMap<String, (f64, Option<String>, &'static str, bool, bool)> =
        IndexMap::new();
    usd_per.insert(
        "USD".to_string(),
        (
            1.0,
            Some(target_day.format("%Y-%m-%d").to_string()),
            "usd_numeraire",
            false,
            false,
        ),
    );
    let mut observed_dates: Vec<String> = Vec::new();
    let mut has_stale_or_missing = false;

    for &ccy in &SUPPORTED_CURRENCIES {
        if ccy == "USD" {
            continue;
        }
        if let Some(&(rate_usd_per_ccy, obs_date)) = fetched.get(ccy) {
            if rate_usd_per_ccy.is_finite() && rate_usd_per_ccy > 0.0 {
                let d_str = obs_date.format("%Y-%m-%d").to_string();
                let stale = (target_day - obs_date).num_days() > 4;
                if stale {
                    has_stale_or_missing = true;
                }
                if !observed_dates.contains(&d_str) {
                    observed_dates.push(d_str.clone());
                }
                usd_per.insert(
                    ccy.to_string(),
                    (
                        rate_usd_per_ccy,
                        Some(d_str),
                        "market_daily_close",
                        false,
                        false,
                    ),
                );
                continue;
            }
        }
        has_stale_or_missing = true;
        usd_per.insert(
            ccy.to_string(),
            (f64::NAN, None, "missing_fx_leg", true, true),
        );
    }

    let mut out_to_rep = val_fx_to_rep.cloned().unwrap_or_default();
    out_to_rep.insert(rep.clone(), 1.0);

    let rep_usd_per_unit = usd_per
        .get(&rep)
        .map(|x| x.0)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            out_to_rep
                .get("USD")
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|rep_per_usd| 1.0 / rep_per_usd)
        });

    let mut legs: Vec<FxLegMetadata> = Vec::new();
    let mut hash_seed = format!("fx|{}|{}", rep, target_day.format("%Y-%m-%d"));

    for &ccy in &SUPPORTED_CURRENCIES {
        let (usd_per_ccy, obs_d, src, is_fb, is_missing) =
            usd_per
                .get(ccy)
                .cloned()
                .unwrap_or((f64::NAN, None, "missing_fx_leg", true, true));
        let eff_obs = obs_d
            .clone()
            .or_else(|| val_fx_dates.and_then(|m| m.get(ccy).cloned()));
        let stale = eff_obs
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .is_some_and(|d| (target_day - d).num_days() > 4);

        if ccy == rep {
            out_to_rep.insert(ccy.to_string(), 1.0);
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: 1.0,
                units: format!("{rep} per 1 {ccy}"),
                source: "identity".to_string(),
                observation_date: eff_obs.clone(),
                effective_close: eff_obs,
                is_fallback: false,
                is_stale: false,
                is_missing: false,
            });
            continue;
        }

        if let (Some(rep_usd), true) = (
            rep_usd_per_unit,
            usd_per_ccy.is_finite() && usd_per_ccy > 0.0,
        ) {
            let rep_per_ccy = usd_per_ccy / rep_usd;
            out_to_rep.insert(ccy.to_string(), rep_per_ccy);
            hash_seed.push_str(&format!("|{ccy}={rep_per_ccy:.10}"));
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: rep_per_ccy,
                units: format!("{rep} per 1 {ccy}"),
                source: src.to_string(),
                observation_date: eff_obs.clone(),
                effective_close: eff_obs,
                is_fallback: is_fb,
                is_stale: stale,
                is_missing: false,
            });
        } else if let Some(&existing_rate) = out_to_rep.get(ccy) {
            if existing_rate.is_finite() && existing_rate > 0.0 {
                hash_seed.push_str(&format!("|{ccy}={existing_rate:.10}"));
                legs.push(FxLegMetadata {
                    pair: format!("{ccy}/{rep}"),
                    base_currency: ccy.to_string(),
                    quote_currency: rep.clone(),
                    rate: existing_rate,
                    units: format!("{rep} per 1 {ccy}"),
                    source: "valuation_fx_table".to_string(),
                    observation_date: eff_obs.clone(),
                    effective_close: eff_obs,
                    is_fallback: false,
                    is_stale: stale,
                    is_missing: false,
                });
            }
        } else {
            has_stale_or_missing = true;
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: 0.0,
                units: format!("{rep} per 1 {ccy}"),
                source: "missing_fx_leg".to_string(),
                observation_date: None,
                effective_close: None,
                is_fallback: true,
                is_stale: true,
                is_missing: is_missing || true,
            });
        }
    }

    observed_dates.sort();
    let effective_fx_date = observed_dates
        .last()
        .cloned()
        .or_else(|| Some(target_day.format("%Y-%m-%d").to_string()));
    let has_mismatched_closes = observed_dates.len() > 1;
    let verified_market_close = !has_stale_or_missing && rep_usd_per_unit.is_some();
    let snapshot = FxSnapshotMetadata {
        snapshot_id: format!("fx_{}", nami_core::hashing::sha256_hex_16(&hash_seed)),
        reporting_currency: rep,
        requested_date: as_of_date.map(|d| d.format("%Y-%m-%d").to_string()),
        effective_date: effective_fx_date.clone(),
        quote_convention: "units_of_reporting_per_1_unit_of_currency (USD pivot)".to_string(),
        precision: 6,
        verified_market_close,
        has_mismatched_closes,
        has_stale_or_missing_legs: has_stale_or_missing,
        legs,
    };
    (out_to_rep, snapshot, effective_fx_date)
}

/// Fast owner-scoped run lookup checking hot cache before falling back to store.
pub async fn get_cached_analysis_run(
    state: &AppState,
    owner_id: &str,
    run_id: &str,
) -> std::result::Result<Option<AnalysisRunRecord>, ApiError> {
    if let Some(hit) = state.analysis_review_cache.get_run(owner_id, run_id) {
        return Ok(Some(hit));
    }
    let fetched = state
        .store
        .get_analysis_run(owner_id, run_id)
        .await
        .map_err(map_store_error)?;
    if let Some(ref run) = fetched {
        state.analysis_review_cache.put_run(run);
    }
    Ok(fetched)
}

/// Persist run to store and warm owner-scoped hot cache.
async fn save_and_cache_run(
    state: &AppState,
    run: &AnalysisRunRecord,
) -> std::result::Result<(), ApiError> {
    state
        .store
        .save_analysis_run(run)
        .await
        .map_err(map_store_error)?;
    state.analysis_review_cache.put_run(run);
    Ok(())
}

/// Load thread runs via `thread.run_ids` in parallel (zero full-collection scan!).
pub async fn load_thread_runs(
    state: &AppState,
    owner_id: &str,
    run_ids: &[String],
) -> Vec<AnalysisRunRecord> {
    let futs = run_ids
        .iter()
        .map(|rid| get_cached_analysis_run(state, owner_id, rid));
    let results = futures_util::future::join_all(futs).await;
    results
        .into_iter()
        .filter_map(|r| r.ok().flatten())
        .collect()
}

/// Atomically mutate an existing `AnalysisThreadRecord` under a per-`(owner_id, analysis_id)`
/// async lock with optimistic-concurrency retry (`expected_version`), never silently dropping
/// concurrent child run registrations or saved comparison views.
pub async fn mutate_thread_atomic<F>(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
    mut mutator: F,
) -> std::result::Result<Option<AnalysisThreadRecord>, ApiError>
where
    F: FnMut(&mut AnalysisThreadRecord),
{
    let lock = state
        .analysis_review_cache
        .thread_lock(owner_id, analysis_id);
    let _guard = lock.lock().await;
    for attempt in 0..4 {
        let Some(mut th) = state
            .store
            .get_analysis_thread(owner_id, analysis_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        let expected_ver = th.version;
        mutator(&mut th);
        match state
            .store
            .save_analysis_thread(&th, Some(expected_ver))
            .await
        {
            Ok(saved) => return Ok(Some(saved)),
            Err(nami_core::errors::NamiError::Conflict(_)) if attempt < 3 => continue,
            Err(e) => return Err(map_store_error(e)),
        }
    }
    Err(ApiError::conflict(format!(
        "Concurrent modification conflict while saving analysis thread '{analysis_id}'."
    )))
}

/// Atomically register a newly persisted `AnalysisRunRecord` inside its owning thread's
/// `run_ids` list (creating zero duplicates) so direct `branch`, `heatmap`, `branch_from_cell`,
/// `complete_matrix_cell`, and `refresh` operations NEVER orphan child runs outside their thread.
pub async fn register_run_in_thread_atomic(
    state: &AppState,
    owner_id: &str,
    run: &AnalysisRunRecord,
    set_active: bool,
) -> std::result::Result<(), ApiError> {
    let rid = run.run_id.clone();
    let default_chart = run.default_chart_id.clone();
    let _ = mutate_thread_atomic(state, owner_id, &run.analysis_id, |th| {
        if !th.run_ids.contains(&rid) {
            th.run_ids.push(rid.clone());
        }
        if set_active {
            th.active_run_id = rid.clone();
            if default_chart.is_some() {
                th.active_chart_id = default_chart.clone();
            }
        }
    })
    .await?;
    Ok(())
}

/// Load a thread together with all verifiable owner-scoped runs belonging to `analysis_id`.
/// If legacy runs exist in storage for the same authorized `(owner_id, analysis_id)` that were
/// dropped from `thread.run_ids` by pre-Phase-77 unlocked writers, append them deterministically
/// in `created_at` order and repair `thread.run_ids` atomically.
pub async fn load_reconciled_thread_with_runs(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
) -> std::result::Result<(AnalysisThreadRecord, Vec<AnalysisRunRecord>), ApiError> {
    let mut thread = state
        .store
        .get_analysis_thread(owner_id, analysis_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Analysis thread '{analysis_id}' not found."))
        })?;
    let mut runs = if !thread.run_ids.is_empty() {
        load_thread_runs(state, owner_id, &thread.run_ids).await
    } else {
        Vec::new()
    };
    let mut listed = state
        .store
        .list_analysis_runs(owner_id, Some(analysis_id))
        .await
        .map_err(map_store_error)?;
    listed.sort_by_key(|r| r.created_at);
    let mut missing_ids: Vec<String> = Vec::new();
    for r in listed {
        if r.owner_id == owner_id
            && r.analysis_id == analysis_id
            && !runs.iter().any(|x| x.run_id == r.run_id)
        {
            if !thread.run_ids.contains(&r.run_id) {
                missing_ids.push(r.run_id.clone());
            }
            state.analysis_review_cache.put_run(&r);
            runs.push(r);
        }
    }
    if !missing_ids.is_empty() {
        let to_add = missing_ids.clone();
        if let Ok(Some(repaired)) = mutate_thread_atomic(state, owner_id, analysis_id, |th| {
            for rid in &to_add {
                if !th.run_ids.contains(rid) {
                    th.run_ids.push(rid.clone());
                }
            }
        })
        .await
        {
            thread = repaired;
        }
    }
    for r in &mut runs {
        for rev in state.get_run_reviews(&r.run_id) {
            if !r.reviews.iter().any(|x| x.review_id == rev.review_id) {
                r.reviews.push(rev);
            }
        }
    }
    Ok((thread, runs))
}

/// Deterministic SHA-256 fingerprint over mutation inputs for idempotent `request_id` replay vs
/// `409 Conflict` detection when a client reuses the same `request_id` with different inputs.
#[allow(clippy::too_many_arguments)]
fn compute_request_fingerprint(
    op: &str,
    parent_run_id: &str,
    secondary_run_id: Option<&str>,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    locked_factors: &[String],
    complete_unspecified: bool,
    cell_coords: Option<(usize, usize)>,
    scoped_unlocks: &[String],
    pricing_date: Option<&str>,
    factor_date: Option<&str>,
) -> String {
    let mut raw = format!(
        "op={op}|parent={parent_run_id}|sec={}|cu={complete_unspecified}|px={}|fac={}",
        secondary_run_id.unwrap_or(""),
        pricing_date.unwrap_or(""),
        factor_date.unwrap_or("")
    );
    if let Some((ri, ci)) = cell_coords {
        raw.push_str(&format!("|cell={ri},{ci}"));
    }
    let mut ov_keys: Vec<String> = factor_overrides
        .keys()
        .map(|k| k.trim().to_ascii_uppercase())
        .collect();
    ov_keys.sort();
    for k in ov_keys {
        let v = factor_overrides
            .iter()
            .find(|(fk, _)| fk.trim().eq_ignore_ascii_case(&k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        raw.push_str(&format!("|O:{k}={v:.10}"));
    }
    let mut dl_keys: Vec<String> = factor_deltas
        .keys()
        .map(|k| k.trim().to_ascii_uppercase())
        .collect();
    dl_keys.sort();
    for k in dl_keys {
        let v = factor_deltas
            .iter()
            .find(|(fk, _)| fk.trim().eq_ignore_ascii_case(&k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        raw.push_str(&format!("|D:{k}={v:.10}"));
    }
    let mut lks: Vec<String> = locked_factors
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    lks.sort();
    lks.dedup();
    raw.push_str(&format!("|L:{}", lks.join(",")));
    let mut uls: Vec<String> = scoped_unlocks
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    uls.sort();
    uls.dedup();
    raw.push_str(&format!("|U:{}", uls.join(",")));
    nami_core::hashing::sha256_hex_16(&raw)
}

/// Check whether `request_id` was already executed for `owner_id`.
/// - Same payload fingerprint -> returns `Ok(Some(existing_run))` (idempotent hit).
/// - Different payload fingerprint -> returns `Err(ApiError::conflict(...))` (`409 Conflict`).
async fn resolve_idempotent_or_conflict(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
    request_id: Option<&str>,
    expected_fingerprint: &str,
) -> std::result::Result<Option<AnalysisRunRecord>, ApiError> {
    let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let existing_opt = if let Some((existing_id, cached_fp)) = state
        .analysis_review_cache
        .get_request_entry(owner_id, req_id)
    {
        if let Some(ref fp) = cached_fp {
            if fp != expected_fingerprint {
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' was already used with different financial inputs (existing run '{existing_id}'). Supply a new request_id for distinct parameters."
                )));
            }
        }
        get_cached_analysis_run(state, owner_id, &existing_id).await?
    } else {
        let listed = state
            .store
            .list_analysis_runs(owner_id, Some(analysis_id))
            .await
            .map_err(map_store_error)?;
        listed
            .into_iter()
            .find(|r| r.request_id.as_deref() == Some(req_id))
    };

    if let Some(existing) = existing_opt {
        match existing.request_fingerprint.as_deref() {
            Some(fp) if fp == expected_fingerprint => return Ok(Some(existing)),
            Some(_) => {
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' was already used with different financial inputs (existing run '{}'). Supply a new request_id for distinct parameters.",
                    existing.run_id
                )));
            }
            None => {
                // Legacy stored record without fingerprint: refuse reuse under a different operation/parent
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' already maps to legacy run '{}' whose input fingerprint cannot be verified. Supply a new request_id.",
                    existing.run_id
                )));
            }
        }
    }
    Ok(None)
}

pub(crate) fn build_provenance(
    run: &AnalysisRunRecord,
    display_ccy: &str,
    translated: bool,
) -> ChartProvenance {
    let cov = run.coverage.as_ref();
    let man = run.run_manifest.as_ref();
    let unresolved = run
        .payload
        .get("valuation_unresolved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    ChartProvenance {
        run_id: run.run_id.clone(),
        scope_label: run.scope_label.clone(),
        reporting_currency: display_ccy.to_string(),
        effective_pricing_date: run.effective_pricing_date.clone(),
        effective_fx_date: run.effective_fx_date.clone(),
        effective_factor_date: run.effective_factor_date.clone(),
        horizon: run.horizon_label.clone(),
        model_version: run.model_version.clone(),
        seed: run.seed.clone(),
        seed_exact: run.seed_exact,
        valuation_unresolved: unresolved,
        proxy_coverage_pct: cov
            .map(|c| c.proxy_modeled_weight)
            .or_else(|| man.and_then(|m| m.proxy_coverage_pct)),
        unmodeled_exposure_pct: cov
            .map(|c| c.unmodeled_weight)
            .or_else(|| man.and_then(|m| m.unmodeled_exposure_pct)),
        unknown_value_count: cov
            .map(|c| c.unknown_value_count)
            .or_else(|| man.map(|m| m.unknown_value_count))
            .unwrap_or(0),
        stale_or_missing_count: cov
            .map(|c| c.stale_price_count + c.missing_price_count)
            .or_else(|| man.map(|m| m.affected_instruments.len()))
            .unwrap_or(0),
        presentation_only_fx_translated: translated,
        fx_verified: run.fx_snapshot.as_ref().map(|f| f.verified_market_close),
        fx_source: run.fx_snapshot.as_ref().and_then(|f| {
            f.legs
                .iter()
                .find(|l| !l.is_missing && l.source != "identity")
                .map(|l| l.source.clone())
        }),
        fx_snapshot_id: run.fx_snapshot.as_ref().map(|f| f.snapshot_id.clone()),
        data_complete: run.data_complete,
        excluded_balance_count: run.excluded_balance_count,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    }
}

/// Shared versioned `nami-chart-v1` chart specification builder used identically by Web UI and MCP Apps hosts.
#[allow(clippy::too_many_arguments)]
pub fn build_chart_spec_for_run(
    run: &AnalysisRunRecord,
    chart_type: AnalysisChartType,
    display_currency: Option<&str>,
    top_n: Option<usize>,
    group_by: Option<&str>,
    selected_id: Option<&str>,
    lang: &str,
    compared_runs: &[AnalysisRunRecord],
) -> AnalysisChartSpec {
    build_chart_spec_for_run_with_baseline(
        run,
        chart_type,
        display_currency,
        top_n,
        group_by,
        selected_id,
        None,
        lang,
        compared_runs,
    )
}

/// Shared chart specification builder honoring an explicit `baseline_run_id` when rendering
/// `ScenarioComparison` (preventing `compare_run_ids[0]` from overriding an explicit baseline).
#[allow(clippy::too_many_arguments)]
pub fn build_chart_spec_for_run_with_baseline(
    run: &AnalysisRunRecord,
    chart_type: AnalysisChartType,
    display_currency: Option<&str>,
    top_n: Option<usize>,
    group_by: Option<&str>,
    selected_id: Option<&str>,
    explicit_baseline_run_id: Option<&str>,
    lang: &str,
    compared_runs: &[AnalysisRunRecord],
) -> AnalysisChartSpec {
    let target_ccy = display_currency
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| run.reporting_currency.clone());
    let (nav_disp, effective_ccy, translated) = match run.nav_reporting {
        Some(n) => match translate_run_amount(run, n, &target_ccy) {
            Some((v, c, tr)) => (Some(v), c, tr),
            None => (Some(n), run.reporting_currency.clone(), false),
        },
        None => (None, run.reporting_currency.clone(), false),
    };
    let chart_id = make_opaque_id(
        "ch",
        &format!("{}:{chart_type:?}:{effective_ccy}", run.run_id),
    );
    let deep_link_path = format!(
        "/?analysis={}&run={}&chart={}",
        run.analysis_id, run.run_id, chart_id
    );
    let prov = build_provenance(run, &effective_ccy, translated);

    match chart_type {
        AnalysisChartType::PnlWaterfall => build_waterfall_chart_spec(
            run,
            chart_id,
            &effective_ccy,
            nav_disp,
            top_n,
            group_by.unwrap_or("holding"),
            selected_id,
            lang,
            prov,
            deep_link_path,
        ),
        AnalysisChartType::RiskVsCapitalScatter => build_risk_scatter_chart_spec(
            run,
            chart_id,
            &effective_ccy,
            nav_disp,
            selected_id,
            lang,
            prov,
            deep_link_path,
        ),
        AnalysisChartType::ScenarioComparison => build_comparison_chart_spec(
            run,
            compared_runs,
            explicit_baseline_run_id,
            chart_id,
            &effective_ccy,
            lang,
            prov,
            deep_link_path,
        ),
        AnalysisChartType::SensitivityHeatmap => {
            if let Some(existing) = run
                .charts
                .iter()
                .find(|c| c.chart_type == AnalysisChartType::SensitivityHeatmap)
            {
                let mut cloned = existing.clone();
                cloned.chart_id = chart_id;
                cloned.chart_version = cloned.chart_version.max(1);
                cloned.selected_id = selected_id.map(str::to_string).or(cloned.selected_id);
                cloned.deep_link_path = deep_link_path;
                cloned.reporting_currency = effective_ccy.clone();
                cloned.provenance = prov;
                if let (Some(hm), Some(nav_val)) = (cloned.heatmap.as_mut(), nav_disp) {
                    for cell in &mut hm.cells {
                        cell.pnl_reporting = Some(cell.pnl_pct * nav_val);
                    }
                    if let Some(bp) = hm.parent_baseline_pnl_pct {
                        hm.parent_baseline_pnl_reporting = Some(bp * nav_val);
                    }
                    if let Some(worst) = hm
                        .cells
                        .iter()
                        .find(|c| (c.row_idx, c.col_idx) == hm.worst_cell)
                    {
                        let worst_money = worst
                            .pnl_reporting
                            .map(|v| format!(" ({})", format_signed_money(v, &effective_ccy)))
                            .unwrap_or_default();
                        let updated_exp = if lang == "ja" {
                            format!(
                                "最悪セルは {} = {}、{} = {} で損益 {:+.2}%{}（最大寄与銘柄: {} {:+.2}%）",
                                hm.x_factor,
                                worst.x_label,
                                hm.y_factor,
                                worst.y_label,
                                worst.pnl_pct * 100.0,
                                worst_money,
                                worst.top_driver_ticker.as_deref().unwrap_or("—"),
                                worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0
                            )
                        } else {
                            format!(
                                "Worst cell is {} = {} and {} = {} with P&L {:+.2}%{} (top drag: {} {:+.2}%).",
                                hm.x_factor,
                                worst.x_label,
                                hm.y_factor,
                                worst.y_label,
                                worst.pnl_pct * 100.0,
                                worst_money,
                                worst.top_driver_ticker.as_deref().unwrap_or("—"),
                                worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0
                            )
                        };
                        hm.worst_cell_explanation = updated_exp.clone();
                        cloned.subtitle = updated_exp;
                    }
                    let mut by_rc: HashMap<(usize, usize), &SensitivityHeatmapCell> =
                        HashMap::with_capacity(hm.cells.len());
                    for c in &hm.cells {
                        by_rc.insert((c.row_idx, c.col_idx), c);
                    }
                    let mut rows = Vec::with_capacity(hm.y_steps_label.len());
                    for (ri, ylbl) in hm.y_steps_label.iter().enumerate() {
                        let mut r = vec![ylbl.clone()];
                        for ci in 0..hm.x_steps_label.len() {
                            let txt = by_rc
                                .get(&(ri, ci))
                                .map(|c| {
                                    let mark = if c.is_worst {
                                        " [WORST]"
                                    } else if c.is_exact_parent {
                                        " [PARENT]"
                                    } else if c.is_nearest_parent {
                                        " [NEAREST]"
                                    } else {
                                        ""
                                    };
                                    let m = c
                                        .pnl_reporting
                                        .map(|v| {
                                            format!(" {}", format_signed_money(v, &effective_ccy))
                                        })
                                        .unwrap_or_default();
                                    format!("{:+.2}%{m}{mark}", c.pnl_pct * 100.0)
                                })
                                .unwrap_or_else(|| "—".to_string());
                            r.push(txt);
                        }
                        rows.push(r);
                    }
                    cloned.table_rows = rows;
                }
                cloned
            } else {
                let req_msg = if lang == "ja" {
                    "2ファクター感応度ヒートマップを表示するには、2つのファクター範囲を指定してグリッドを生成してください（例:「SPY -20%〜0% と USD/JPY -10%〜+10% の5%刻みヒートマップ」）。".to_string()
                } else {
                    "Generate a two-factor sensitivity grid (e.g. 'Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points') to populate this heatmap.".to_string()
                };
                AnalysisChartSpec {
                    spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
                    chart_id,
                    chart_version: 1,
                    run_id: run.run_id.clone(),
                    compared_run_ids: Vec::new(),
                    chart_type: AnalysisChartType::SensitivityHeatmap,
                    title: if lang == "ja" {
                        format!("2ファクター感応度ヒートマップ — {}", run.scope_label)
                    } else {
                        format!("Two-Factor Sensitivity Heatmap — {}", run.scope_label)
                    },
                    subtitle: req_msg.clone(),
                    language: lang.to_string(),
                    reporting_currency: effective_ccy,
                    units: "pct_and_reporting".to_string(),
                    value_domain: [0.0, 0.0],
                    aggregation: "grid_not_computed".to_string(),
                    precision: 2,
                    ordering: "axis_ascending".to_string(),
                    color_semantics: "diverging_pnl_heatmap".to_string(),
                    selected_id: None,
                    series: Vec::new(),
                    waterfall_bars: Vec::new(),
                    scatter_points: Vec::new(),
                    heatmap: None,
                    comparison_bridge: None,
                    table_columns: Vec::new(),
                    table_rows: Vec::new(),
                    warnings: run.warnings.clone(),
                    data_requirement: Some(req_msg),
                    provenance: prov,
                    deep_link_path,
                }
            }
        }
        AnalysisChartType::RiskTurnoverFrontier => {
            build_frontier_chart_spec(run, chart_id, &effective_ccy, lang, prov, deep_link_path)
        }
        AnalysisChartType::AllocationLiquidity => build_allocation_chart_spec(
            run,
            chart_id,
            &effective_ccy,
            nav_disp,
            lang,
            prov,
            deep_link_path,
        ),
        AnalysisChartType::LossDistribution => build_loss_distribution_chart_spec(
            run,
            chart_id,
            &effective_ccy,
            nav_disp,
            lang,
            prov,
            deep_link_path,
        ),
        AnalysisChartType::NavDrawdown => {
            build_nav_drawdown_chart_spec(run, chart_id, &effective_ccy, lang, prov, deep_link_path)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_waterfall_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    top_n: Option<usize>,
    group_by: &str,
    selected_id: Option<&str>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let pnl = run.payload.get("portfolio_pnl");
    if pnl.is_none() || pnl == Some(&Value::Null) {
        let req_msg = if lang == "ja" {
            "損益ウォーターフォールを表示するには、先にストレスシナリオを実行してください（現在のランにはシナリオ損益がありません）。".to_string()
        } else {
            "Run a stress scenario first to view P&L waterfall attribution (this run does not contain scenario P&L output).".to_string()
        };
        return AnalysisChartSpec {
            spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
            chart_id,
            chart_version: 1,
            run_id: run.run_id.clone(),
            compared_run_ids: Vec::new(),
            chart_type: AnalysisChartType::PnlWaterfall,
            title: if lang == "ja" {
                format!("損益ウォーターフォール — {}", run.scope_label)
            } else {
                format!("P&L Waterfall — {}", run.scope_label)
            },
            subtitle: req_msg.clone(),
            language: lang.to_string(),
            reporting_currency: ccy.to_string(),
            units: "pct_and_reporting".to_string(),
            value_domain: [0.0, 0.0],
            aggregation: "unavailable".to_string(),
            precision: 2,
            ordering: "abs_impact_desc".to_string(),
            color_semantics: "gain_loss_total".to_string(),
            selected_id: None,
            series: Vec::new(),
            waterfall_bars: Vec::new(),
            scatter_points: Vec::new(),
            heatmap: None,
            comparison_bridge: None,
            table_columns: Vec::new(),
            table_rows: Vec::new(),
            warnings: run.warnings.clone(),
            data_requirement: Some(req_msg),
            provenance: prov,
            deep_link_path,
        };
    }
    let total_pnl = pnl
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let mut raw_items: Vec<(String, String, f64, bool)> = Vec::new();
    if group_by == "factor" {
        let map_obj = pnl.and_then(|p| {
            p.get("by_factor_conditional_shapley_explicit")
                .and_then(Value::as_object)
                .or_else(|| p.get("by_factor_naive").and_then(Value::as_object))
        });
        if let Some(m) = map_obj {
            for (k, v) in m {
                if let Some(fv) = v.as_f64() {
                    if fv.abs() > 1e-7 {
                        let lbl = factor_by_name(k)
                            .map(|f| format!("{} ({k})", f.short_label))
                            .unwrap_or_else(|| k.clone());
                        raw_items.push((k.clone(), lbl, fv, false));
                    }
                }
            }
        }
    } else if group_by == "account" && !run.resolved_positions.is_empty() {
        let by_tk = pnl
            .and_then(|p| p.get("by_ticker_total"))
            .and_then(Value::as_object);
        let mut by_acct: IndexMap<String, f64> = IndexMap::new();
        let mut ticker_total_qty: HashMap<String, f64> = HashMap::new();
        for pos in &run.resolved_positions {
            *ticker_total_qty
                .entry(pos.ticker.to_ascii_uppercase())
                .or_insert(0.0) += pos.quantity.abs();
        }
        for pos in &run.resolved_positions {
            let tk = pos.ticker.to_ascii_uppercase();
            let tk_pnl = by_tk
                .and_then(|m| m.get(&tk))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let denom = ticker_total_qty.get(&tk).copied().unwrap_or(1.0).max(1e-9);
            let share = pos.quantity.abs() / denom;
            let acct = pos
                .account
                .clone()
                .unwrap_or_else(|| "Unassigned".to_string());
            *by_acct.entry(acct).or_insert(0.0) += tk_pnl * share;
        }
        for (acct, val) in by_acct {
            if val.abs() > 1e-7 {
                raw_items.push((acct.clone(), acct, val, false));
            }
        }
    } else {
        // Default: by holding (`by_ticker_total`)
        if let Some(m) = pnl
            .and_then(|p| p.get("by_ticker_total"))
            .and_then(Value::as_object)
        {
            for (k, v) in m {
                if let Some(fv) = v.as_f64() {
                    if fv.abs() > 1e-7 {
                        let is_proxy = run
                            .resolved_positions
                            .iter()
                            .any(|p| p.ticker.eq_ignore_ascii_case(k) && p.risk_proxy.is_some());
                        raw_items.push((k.clone(), k.clone(), fv, is_proxy));
                    }
                }
            }
        }
    }

    // Sort by absolute impact descending
    raw_items.sort_by(|a, b| b.2.abs().total_cmp(&a.2.abs()));
    let limit = top_n.unwrap_or(8).clamp(1, 20);
    let mut kept = Vec::new();
    let mut other_sum = 0.0_f64;
    let mut other_count = 0_usize;
    for (idx, item) in raw_items.into_iter().enumerate() {
        if idx < limit {
            kept.push(item);
        } else {
            other_sum += item.2;
            other_count += 1;
        }
    }
    if other_count > 0 && other_sum.abs() > 1e-7 {
        let lbl = if lang == "ja" {
            format!("その他 ({other_count})")
        } else {
            format!("Other ({other_count})")
        };
        kept.push(("__other__".to_string(), lbl, other_sum, false));
    }

    let sum_items: f64 = kept.iter().map(|x| x.2).sum();
    let residual = total_pnl - sum_items;
    let mut bars = Vec::new();
    let mut running = 0.0_f64;
    let mut min_y = 0.0_f64;
    let mut max_y = 0.0_f64;

    for (id, label, delta, is_proxy) in kept {
        let is_other_row = id == "__other__";
        let start = running;
        running += delta;
        min_y = min_y.min(start).min(running);
        max_y = max_y.max(start).max(running);
        bars.push(WaterfallBarPoint {
            id,
            label,
            start_pct: start,
            end_pct: running,
            delta_pct: delta,
            delta_reporting: nav_disp.map(|n| delta * n),
            market_pnl_pct: Some(delta),
            fx_pnl_pct: None,
            cross_pnl_pct: None,
            is_residual: false,
            is_total: false,
            is_proxy,
            is_other: is_other_row,
            other_count: if is_other_row {
                Some(other_count)
            } else {
                None
            },
            contrarian: false,
            baseline_pct: None,
            target_pct: None,
            baseline_reporting: None,
            target_reporting: None,
            status: None,
            warning: None,
        });
    }
    if residual.abs() > 1e-6 {
        let start = running;
        running += residual;
        min_y = min_y.min(start).min(running);
        max_y = max_y.max(start).max(running);
        bars.push(WaterfallBarPoint {
            id: "__residual__".to_string(),
            label: if lang == "ja" {
                "残差 / 未照合".to_string()
            } else {
                "Residual / Unexplained".to_string()
            },
            start_pct: start,
            end_pct: running,
            delta_pct: residual,
            delta_reporting: nav_disp.map(|n| residual * n),
            market_pnl_pct: None,
            fx_pnl_pct: None,
            cross_pnl_pct: None,
            is_residual: true,
            is_total: false,
            is_proxy: false,
            is_other: false,
            other_count: None,
            contrarian: false,
            baseline_pct: None,
            target_pct: None,
            baseline_reporting: None,
            target_reporting: None,
            status: None,
            warning: None,
        });
    }
    min_y = min_y.min(total_pnl);
    max_y = max_y.max(total_pnl);
    bars.push(WaterfallBarPoint {
        id: "__total__".to_string(),
        label: if lang == "ja" {
            "ポートフォリオ合計".to_string()
        } else {
            "Total Portfolio P&L".to_string()
        },
        start_pct: 0.0,
        end_pct: total_pnl,
        delta_pct: total_pnl,
        delta_reporting: nav_disp.map(|n| total_pnl * n),
        market_pnl_pct: None,
        fx_pnl_pct: None,
        cross_pnl_pct: None,
        is_residual: false,
        is_total: true,
        is_proxy: false,
        is_other: false,
        other_count: None,
        contrarian: false,
        baseline_pct: None,
        target_pct: None,
        baseline_reporting: None,
        target_reporting: None,
        status: None,
        warning: None,
    });

    let table_columns = vec![
        if lang == "ja" {
            "項目".into()
        } else {
            "Item".into()
        },
        if lang == "ja" {
            "寄与 (%)".into()
        } else {
            "Impact (%)".into()
        },
        format!("{} ({ccy})", if lang == "ja" { "損益額" } else { "P&L" }),
        if lang == "ja" {
            "備考".into()
        } else {
            "Notes".into()
        },
    ];
    let table_rows: Vec<Vec<String>> = bars
        .iter()
        .map(|b| {
            vec![
                b.label.clone(),
                format!("{:+.2}%", b.delta_pct * 100.0),
                b.delta_reporting
                    .map(|v| format_signed_money(v, ccy))
                    .unwrap_or_else(|| "—".to_string()),
                if b.is_total {
                    if lang == "ja" {
                        "調整後合計".to_string()
                    } else {
                        "Reconciled Total".to_string()
                    }
                } else if b.is_residual {
                    if lang == "ja" {
                        "残差".to_string()
                    } else {
                        "Residual".to_string()
                    }
                } else if b.is_proxy {
                    if lang == "ja" {
                        "プロキシ適用".to_string()
                    } else {
                        "Proxy-mapped".to_string()
                    }
                } else {
                    String::new()
                },
            ]
        })
        .collect();

    let title = if lang == "ja" {
        format!(
            "損益ウォーターフォール — {} ({})",
            run.branch_label, run.scope_label
        )
    } else {
        format!("P&L Waterfall — {} ({})", run.branch_label, run.scope_label)
    };
    let subtitle = format!(
        "{} · {} {:+.2}%{}",
        run.horizon_label,
        if lang == "ja" { "合計" } else { "Total" },
        total_pnl * 100.0,
        nav_disp
            .map(|n| format!(" ({})", format_signed_money(total_pnl * n, ccy)))
            .unwrap_or_default()
    );

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::PnlWaterfall,
        title,
        subtitle,
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [min_y.min(-0.01), max_y.max(0.01)],
        aggregation: format!("top_{limit}_plus_other_by_{group_by}"),
        precision: 2,
        ordering: "abs_impact_desc".to_string(),
        color_semantics: "gain_loss_total".to_string(),
        selected_id: selected_id.map(str::to_string),
        series: Vec::new(),
        waterfall_bars: bars,
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns,
        table_rows,
        warnings: run.warnings.clone(),
        data_requirement: None,
        provenance: prov,
        deep_link_path,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_risk_scatter_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    selected_id: Option<&str>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let by_tk = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("by_ticker_total"))
        .and_then(Value::as_object);
    let risk_obj = run.payload.get("risk_analytics").or(Some(&run.payload));
    let mut points = Vec::new();
    let mut max_axis = 0.05_f64;

    if let Some(arr) = risk_obj
        .and_then(|r| r.get("risk_vs_capital"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let ticker = item
                .get("ticker")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if ticker.is_empty() {
                continue;
            }
            let w = item.get("weight").and_then(Value::as_f64).unwrap_or(0.0);
            let rs = item
                .get("risk_contribution_share")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let ratio = item
                .get("risk_to_capital_ratio")
                .and_then(Value::as_f64)
                .unwrap_or_else(|| if w.abs() > 1e-6 { rs / w.abs() } else { 0.0 });
            let sc_loss = by_tk.and_then(|m| m.get(&ticker)).and_then(Value::as_f64);
            max_axis = max_axis.max(w.abs()).max(rs.abs());
            points.push(ScatterPoint {
                id: ticker.clone(),
                ticker: ticker.clone(),
                label: item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&ticker)
                    .to_string(),
                capital_weight: w,
                risk_share: rs,
                risk_to_capital_ratio: ratio,
                scenario_loss_pct: sc_loss,
                scenario_loss_reporting: sc_loss.and_then(|l| nav_disp.map(|n| l * n)),
                mtm_reporting: item
                    .get("mtm_reporting")
                    .and_then(Value::as_f64)
                    .and_then(|v| translate_run_amount(run, v, ccy).map(|(tr, _, _)| tr))
                    .or_else(|| nav_disp.map(|n| w * n)),
                sector: item
                    .get("sector")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                account: item
                    .get("account")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                pricing_status: item
                    .get("pricing_status")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                risk_coverage_status: item
                    .get("risk_coverage_status")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                risk_proxy_summary: item
                    .get("risk_proxy_summary")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }
    points.sort_by(|a, b| b.risk_share.abs().total_cmp(&a.risk_share.abs()));

    let ranked_series = ChartSeries {
        id: "risk_vs_capital_ranked".to_string(),
        label: if lang == "ja" {
            "リスク寄与 vs 構成比".to_string()
        } else {
            "Risk Share vs Capital Weight".to_string()
        },
        unit: "pct".to_string(),
        color_role: "accent".to_string(),
        points: points
            .iter()
            .take(10)
            .map(|p| ChartDataPoint {
                id: p.ticker.clone(),
                label: p.ticker.clone(),
                value: p.risk_share,
                secondary_value: Some(p.capital_weight),
                pct_value: Some(p.risk_to_capital_ratio),
                category: p.sector.clone(),
                color_role: if p.risk_to_capital_ratio > 1.15 {
                    "loss".to_string()
                } else {
                    "accent".to_string()
                },
                detail: Some(format!("{:.2}x risk/capital", p.risk_to_capital_ratio)),
                infeasible: false,
                is_reference: false,
            })
            .collect(),
    };

    let table_columns = vec![
        if lang == "ja" {
            "銘柄".into()
        } else {
            "Holding".into()
        },
        if lang == "ja" {
            "構成比".into()
        } else {
            "Capital Wt".into()
        },
        if lang == "ja" {
            "リスク寄与".into()
        } else {
            "Risk Share".into()
        },
        if lang == "ja" {
            "リスク/資本比".into()
        } else {
            "Risk / Cap".into()
        },
        format!(
            "{} ({ccy})",
            if lang == "ja" {
                "シナリオ損益"
            } else {
                "Scenario P&L"
            }
        ),
    ];
    let table_rows: Vec<Vec<String>> = points
        .iter()
        .map(|p| {
            vec![
                p.ticker.clone(),
                format!("{:.2}%", p.capital_weight * 100.0),
                format!("{:.2}%", p.risk_share * 100.0),
                format!("{:.2}×", p.risk_to_capital_ratio),
                p.scenario_loss_pct
                    .map(|l| {
                        let rep = p
                            .scenario_loss_reporting
                            .map(|v| format!(" ({})", format_signed_money(v, ccy)))
                            .unwrap_or_default();
                        format!("{:+.2}%{rep}", l * 100.0)
                    })
                    .unwrap_or_else(|| "—".to_string()),
            ]
        })
        .collect();

    let data_req = if points.is_empty() {
        Some(if lang == "ja" {
            "リスク寄与対資本ウェイト散布図を表示するには、共分散リスク分析が計算されたランを選択してください。".to_string()
        } else {
            "Select a run with computed covariance risk analytics to display the Risk vs. Capital Weight scatter.".to_string()
        })
    } else {
        None
    };

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::RiskVsCapitalScatter,
        title: if lang == "ja" {
            format!("リスク寄与 vs 構成比 — {}", run.scope_label)
        } else {
            format!("Risk Contribution vs. Capital Weight — {}", run.scope_label)
        },
        subtitle: if lang == "ja" {
            "対角線より上の銘柄は、保有比率以上にポートフォリオ変動へ寄与しています".to_string()
        } else {
            "Holdings above the 1:1 diagonal contribute more portfolio risk than their capital weight.".to_string()
        },
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct".to_string(),
        value_domain: [0.0, (max_axis * 1.15).min(1.0)],
        aggregation: "all_modeled_holdings".to_string(),
        precision: 2,
        ordering: "risk_share_desc".to_string(),
        color_semantics: "risk_concentration".to_string(),
        selected_id: selected_id.map(str::to_string),
        series: vec![ranked_series],
        waterfall_bars: Vec::new(),
        scatter_points: points,
        heatmap: None,
        comparison_bridge: None,
        table_columns,
        table_rows,
        warnings: run.warnings.clone(),
        data_requirement: data_req,
        provenance: prov,
        deep_link_path,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_comparison_chart_spec(
    primary: &AnalysisRunRecord,
    others: &[AnalysisRunRecord],
    explicit_baseline_run_id: Option<&str>,
    chart_id: String,
    ccy: &str,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    // Explicit baseline precedence:
    // 1. If `explicit_baseline_run_id` is provided, place that run FIRST (index 0), then
    //    `primary` (if distinct) followed by remaining `others` in caller order.
    // 2. Else if `others` ALREADY includes `primary`, preserve `others`' explicit order
    //    (e.g. `[parent, child]` from branch creation).
    // 3. Else place `primary` FIRST (index 0) and append `others` in caller order.
    let mut all: Vec<&AnalysisRunRecord> = Vec::new();
    if let Some(bid) = explicit_baseline_run_id.filter(|s| !s.trim().is_empty()) {
        if primary.run_id == bid {
            all.push(primary);
        } else if let Some(found) = others.iter().find(|r| r.run_id == bid) {
            all.push(found);
        }
        if !all.iter().any(|x| x.run_id == primary.run_id) {
            all.push(primary);
        }
        for r in others {
            if !all.iter().any(|x| x.run_id == r.run_id) {
                all.push(r);
            }
        }
    } else if others.iter().any(|r| r.run_id == primary.run_id) {
        for r in others {
            if !all.iter().any(|x| x.run_id == r.run_id) {
                all.push(r);
            }
        }
    } else {
        all.push(primary);
        for r in others {
            if !all.iter().any(|x| x.run_id == r.run_id) {
                all.push(r);
            }
        }
    }

    let mut min_v = 0.0_f64;
    let mut max_v = 0.0_f64;
    let mut pts = Vec::new();
    let mut table_rows = Vec::new();
    let mut warnings = primary.warnings.clone();
    let base_pnl_opt = all.first().and_then(|r| {
        r.payload
            .get("portfolio_pnl")
            .and_then(|p| p.get("total_pnl"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
    });
    if base_pnl_opt.is_none() {
        warnings.push("Baseline run is missing modeled portfolio_pnl.total_pnl; relative deltas are unavailable.".to_string());
    }

    for (idx, r) in all.iter().enumerate() {
        let pnl_opt = r
            .payload
            .get("portfolio_pnl")
            .and_then(|p| p.get("total_pnl"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());
        let nav_c = r
            .nav_reporting
            .and_then(|n| translate_run_amount(r, n, ccy).map(|(v, _, _)| v));
        let amt = pnl_opt.and_then(|p| nav_c.map(|n| p * n));
        let delta_pp = pnl_opt.zip(base_pnl_opt).map(|(p, b)| (p - b) * 100.0);
        if let Some(p) = pnl_opt {
            min_v = min_v.min(p);
            max_v = max_v.max(p);
        } else {
            warnings.push(format!(
                "Run '{}' ({}) is missing portfolio_pnl.total_pnl; value not substituted with zero.",
                r.branch_label, r.run_id
            ));
        }
        pts.push(ChartDataPoint {
            id: r.run_id.clone(),
            label: r.branch_label.clone(),
            value: pnl_opt.unwrap_or(0.0),
            secondary_value: amt,
            pct_value: delta_pp,
            category: Some(format!("{:?}", r.operation_kind)),
            color_role: if idx == 0 {
                "reference".to_string()
            } else if let Some(d) = delta_pp {
                if d < -1e-6 {
                    "loss".to_string()
                } else if d > 1e-6 {
                    "gain".to_string()
                } else {
                    "neutral".to_string()
                }
            } else {
                "muted".to_string()
            },
            detail: Some(match pnl_opt {
                Some(p) => format!(
                    "{:+.2}%{}",
                    p * 100.0,
                    amt.map(|a| format!(" · {}", format_signed_money(a, ccy)))
                        .unwrap_or_default()
                ),
                None => "Unavailable".to_string(),
            }),
            infeasible: pnl_opt.is_none(),
            is_reference: idx == 0,
        });
        table_rows.push(vec![
            r.branch_label.clone(),
            r.run_id.clone(),
            pnl_opt
                .map(|p| format!("{:+.2}%", p * 100.0))
                .unwrap_or_else(|| "Unavailable".to_string()),
            amt.map(|a| format_signed_money(a, ccy))
                .unwrap_or_else(|| "—".to_string()),
            if idx == 0 {
                if lang == "ja" {
                    "基準".to_string()
                } else {
                    "Baseline".to_string()
                }
            } else {
                delta_pp
                    .map(|d| format!("{d:+.2} pp"))
                    .unwrap_or_else(|| "Unavailable".to_string())
            },
        ]);
    }

    let cmp_req = if all.len() < 2 {
        Some(if lang == "ja" {
            "シナリオ比較を表示するには、少なくとも2つの分岐ラン（例: 元ケースと編集ケース）が必要です。".to_string()
        } else {
            "Create at least one branch or assumption edit so two or more cases can be compared side by side.".to_string()
        })
    } else {
        None
    };

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: primary.run_id.clone(),
        compared_run_ids: all.iter().map(|r| r.run_id.clone()).collect(),
        chart_type: AnalysisChartType::ScenarioComparison,
        title: if lang == "ja" {
            format!("シナリオ分岐比較（同一スケール · {ccy}）")
        } else {
            format!("Scenario Branch Comparison (Matched Scale · {ccy})")
        },
        subtitle: format!(
            "{} cases on pinned {} holdings",
            all.len(),
            primary.scope_label
        ),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [min_v.min(-0.01) * 1.15, max_v.max(0.01) * 1.15],
        aggregation: "matched_scale_branches".to_string(),
        precision: 2,
        ordering: "chronological".to_string(),
        color_semantics: "comparison_delta".to_string(),
        selected_id: Some(primary.run_id.clone()),
        series: vec![ChartSeries {
            id: "branch_comparison".to_string(),
            label: if lang == "ja" {
                "シナリオ損益".to_string()
            } else {
                "Scenario P&L".to_string()
            },
            unit: "pct".to_string(),
            color_role: "accent".to_string(),
            points: pts,
        }],
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec![
            if lang == "ja" {
                "ケース".into()
            } else {
                "Case".into()
            },
            "Run ID".to_string(),
            if lang == "ja" {
                "損益 (%)".into()
            } else {
                "P&L (%)".into()
            },
            format!("P&L ({ccy})"),
            if lang == "ja" {
                "差分 (pp)".into()
            } else {
                "Delta vs Base (pp)".into()
            },
        ],
        table_rows,
        warnings,
        data_requirement: cmp_req,
        provenance: prov,
        deep_link_path,
    }
}

fn build_frontier_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut pts = Vec::new();
    let mut rows = Vec::new();
    let mut min_v = 0.0_f64;
    let mut max_v = 0.30_f64;
    let req_cap = run
        .payload
        .get("requested_constraints")
        .and_then(|c| c.get("max_turnover"))
        .and_then(Value::as_f64);
    if let Some(arr) = run.payload.get("frontier").and_then(Value::as_array) {
        for p in arr {
            let lbl = p
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Point")
                .to_string();
            let to = p.get("turnover").and_then(Value::as_f64).unwrap_or(0.0);
            let vol = p
                .get("annualized_vol")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let feasible = p.get("feasible").and_then(Value::as_bool).unwrap_or(true);
            max_v = max_v.max(vol);
            min_v = min_v.min(vol);
            pts.push(ChartDataPoint {
                id: lbl.clone(),
                label: lbl.clone(),
                value: vol,
                secondary_value: Some(to),
                pct_value: p.get("worst_stress_pnl").and_then(Value::as_f64),
                category: Some(if feasible { "feasible" } else { "infeasible" }.to_string()),
                color_role: if !feasible {
                    "loss".to_string()
                } else if lbl.eq_ignore_ascii_case("current") {
                    "reference".to_string()
                } else {
                    "accent".to_string()
                },
                detail: Some(format!(
                    "Turnover {:.2}% · Vol {:.2}%{}",
                    to * 100.0,
                    vol * 100.0,
                    if feasible { "" } else { " (INFEASIBLE)" }
                )),
                infeasible: !feasible,
                is_reference: lbl.eq_ignore_ascii_case("current"),
            });
            rows.push(vec![
                lbl,
                format!("{:.2}%", to * 100.0),
                format!("{:.2}%", vol * 100.0),
                if feasible { "Feasible" } else { "Infeasible" }.to_string(),
            ]);
        }
    }
    let fr_req = if pts.is_empty() {
        Some(if lang == "ja" {
            "リスク対回転率フロンティアを表示するには、制約付きポートフォリオ最適化（例:「回転率10%上限でボラティリティを最小化」）を実行してください。".to_string()
        } else {
            "Run constrained portfolio optimization (e.g. 'Minimize volatility at 10% turnover') to generate a Risk vs. Turnover frontier.".to_string()
        })
    } else {
        None
    };
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::RiskTurnoverFrontier,
        title: if lang == "ja" {
            format!("リスク vs 回転率フロンティア — {}", run.scope_label)
        } else {
            format!("Risk vs. Turnover Frontier — {}", run.scope_label)
        },
        subtitle: fr_req.clone().unwrap_or_else(|| {
            req_cap
                .map(|c| format!("Requested turnover cap: {:.2}%", c * 100.0))
                .unwrap_or_else(|| "Constrained optimization frontier".to_string())
        }),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct".to_string(),
        value_domain: if pts.is_empty() {
            [0.0, 0.0]
        } else {
            [min_v, (max_v * 1.1).max(0.05)]
        },
        aggregation: "frontier_points".to_string(),
        precision: 2,
        ordering: "turnover_asc".to_string(),
        color_semantics: "feasibility_frontier".to_string(),
        selected_id: None,
        series: if pts.is_empty() {
            Vec::new()
        } else {
            vec![ChartSeries {
                id: "frontier".to_string(),
                label: "Volatility vs Turnover".to_string(),
                unit: "pct".to_string(),
                color_role: "accent".to_string(),
                points: pts,
            }]
        },
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec![
            "Point".into(),
            "Turnover".into(),
            "Ann. Vol".into(),
            "Status".into(),
        ],
        table_rows: rows,
        warnings: run.warnings.clone(),
        data_requirement: fr_req,
        provenance: prov,
        deep_link_path,
    }
}

fn build_allocation_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    // Prefer real valued positions (preserving actual instruments, native cash per currency,
    // and real liquidity tiers) over collapsed proxy-only risk weights!
    struct AllocItem {
        id: String,
        label: String,
        bucket: String,
        liquidity: String,
        weight: f64,
        amt: Option<f64>,
        is_cash: bool,
    }
    let mut items: Vec<AllocItem> = Vec::new();
    if let Some(vpos) = run
        .payload
        .get("valuation_positions")
        .and_then(Value::as_array)
    {
        for p in vpos {
            let tk = p.get("ticker").and_then(Value::as_str).unwrap_or("");
            let name = p
                .get("instrument_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(tk);
            let w = p.get("weight").and_then(Value::as_f64).unwrap_or(0.0);
            let mv_base = p.get("reporting_market_value").and_then(Value::as_f64);
            let mv_disp = mv_base
                .and_then(|v| translate_run_amount(run, v, ccy).map(|(tr, _, _)| tr))
                .or_else(|| nav_disp.map(|n| w * n));
            let ac = p
                .get("asset_class")
                .and_then(Value::as_str)
                .unwrap_or("security");
            let liq = p
                .get("liquidity_tier")
                .and_then(Value::as_str)
                .unwrap_or("liquid");
            let is_cash = ac.contains("cash")
                || ac.contains("deposit")
                || ac.contains("money_market")
                || tk.eq_ignore_ascii_case("CASH")
                || tk.to_ascii_uppercase().starts_with("CASH-");
            if !tk.is_empty() && (w.abs() > 1e-6 || mv_disp.is_some_and(|v| v.abs() > 1e-4)) {
                items.push(AllocItem {
                    id: p
                        .get("position_id")
                        .and_then(Value::as_str)
                        .unwrap_or(tk)
                        .to_string(),
                    label: if name != tk && !name.is_empty() {
                        format!("{tk} ({name})")
                    } else {
                        tk.to_string()
                    },
                    bucket: if is_cash {
                        format!(
                            "Native Cash ({})",
                            p.get("currency").and_then(Value::as_str).unwrap_or(ccy)
                        )
                    } else {
                        ac.replace('_', " ")
                    },
                    liquidity: liq.to_string(),
                    weight: w,
                    amt: mv_disp,
                    is_cash,
                });
            }
        }
    }
    if items.is_empty() {
        for (tk, &w) in &run.holdings_weights {
            let is_cash =
                tk.eq_ignore_ascii_case("CASH") || tk.to_ascii_uppercase().starts_with("CASH-");
            items.push(AllocItem {
                id: tk.clone(),
                label: tk.clone(),
                bucket: if is_cash {
                    "Native Cash".to_string()
                } else {
                    "Security".to_string()
                },
                liquidity: if is_cash {
                    "immediate".to_string()
                } else {
                    "liquid".to_string()
                },
                weight: w,
                amt: nav_disp.map(|n| w * n),
                is_cash,
            });
        }
    }
    items.sort_by(|a, b| b.weight.abs().total_cmp(&a.weight.abs()));

    let mut pts = Vec::with_capacity(items.len());
    let mut rows = Vec::with_capacity(items.len());
    for it in items {
        pts.push(ChartDataPoint {
            id: it.id,
            label: it.label.clone(),
            value: it.weight,
            secondary_value: it.amt,
            pct_value: Some(it.weight),
            category: Some(if it.is_cash {
                "native_cash".to_string()
            } else {
                it.liquidity.clone()
            }),
            color_role: if it.is_cash { "gain" } else { "accent" }.to_string(),
            detail: Some(format!(
                "{} · {}{}",
                it.bucket,
                it.liquidity,
                it.amt
                    .map(|a| format!(" · {}", format_money(a, ccy)))
                    .unwrap_or_default()
            )),
            infeasible: false,
            is_reference: false,
        });
        rows.push(vec![
            it.label,
            it.bucket,
            it.liquidity,
            format!("{:.2}%", it.weight * 100.0),
            it.amt
                .map(|a| format_money(a, ccy))
                .unwrap_or_else(|| "—".to_string()),
        ]);
    }
    let alloc_req = if pts.is_empty() {
        Some(if lang == "ja" {
            "資産配分を表示できる保有明細がありません。".to_string()
        } else {
            "No valued holdings or weights are available on this run for allocation breakdown."
                .to_string()
        })
    } else {
        None
    };
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::AllocationLiquidity,
        title: if lang == "ja" {
            format!("資産配分 & 流動性・現金分離 — {}", run.scope_label)
        } else {
            format!("Allocation, Liquidity & Native Cash — {}", run.scope_label)
        },
        subtitle: format!(
            "Reporting currency: {ccy} · {}",
            if run.resolved_positions.is_empty() {
                "Modeled weights"
            } else {
                "Actual instruments & native cash"
            }
        ),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [0.0, 1.0],
        aggregation: "by_instrument_liquidity_cash_separate".to_string(),
        precision: 2,
        ordering: "weight_desc".to_string(),
        color_semantics: "cash_vs_securities".to_string(),
        selected_id: None,
        series: if pts.is_empty() {
            Vec::new()
        } else {
            vec![ChartSeries {
                id: "allocation".to_string(),
                label: "Allocation".to_string(),
                unit: "pct".to_string(),
                color_role: "accent".to_string(),
                points: pts,
            }]
        },
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec![
            "Instrument".into(),
            "Bucket".into(),
            "Liquidity".into(),
            "Weight".into(),
            format!("Value ({ccy})"),
        ],
        table_rows: rows,
        warnings: run.warnings.clone(),
        data_requirement: alloc_req,
        provenance: prov,
        deep_link_path,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_loss_distribution_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut pts = Vec::new();
    let mut rows = Vec::new();
    let mut max_v = 0.0_f64;
    let var_es = run
        .payload
        .get("risk_analytics")
        .or(Some(&run.payload))
        .and_then(|r| r.get("var_es"))
        .or_else(|| {
            run.payload
                .get("distributions")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
        });
    let horizon_lbl = var_es
        .and_then(|v| v.get("horizon_weeks").and_then(Value::as_f64))
        .map(|w| {
            if (w - 1.0).abs() < 0.1 {
                "1W".to_string()
            } else {
                format!("{:.0}W", w)
            }
        })
        .unwrap_or_else(|| run.horizon_label.clone());

    if let Some(ve) = var_es {
        for (k, lbl) in [
            ("var_95_pct", "VaR 95%"),
            ("es_95_pct", "ES 95%"),
            ("var_99_pct", "VaR 99%"),
            ("es_99_pct", "ES 99%"),
        ] {
            if let Some(v) = ve.get(k).and_then(Value::as_f64) {
                let mag = v.abs();
                max_v = max_v.max(mag);
                let amt = nav_disp.map(|n| -mag * n);
                pts.push(ChartDataPoint {
                    id: k.to_string(),
                    label: format!("{lbl} ({horizon_lbl})"),
                    value: mag,
                    secondary_value: amt,
                    pct_value: Some(mag),
                    category: Some("tail_risk".to_string()),
                    color_role: "loss".to_string(),
                    detail: amt.map(|a| format_signed_money(a, ccy)),
                    infeasible: false,
                    is_reference: false,
                });
                rows.push(vec![
                    format!("{lbl} ({horizon_lbl})"),
                    format!("-{:.2}%", mag * 100.0),
                    amt.map(|a| format_signed_money(a, ccy))
                        .unwrap_or_else(|| "—".to_string()),
                ]);
            }
        }
    }
    let req = if pts.is_empty() {
        Some(if lang == "ja" {
            "損失分布（VaR / ES）を表示するには、リスク分析または1週間予測モンテカルロ実行済みのランが必要です。".to_string()
        } else {
            "Run covariance risk analytics or 1-week Monte Carlo VaR/ES to populate the loss distribution chart.".to_string()
        })
    } else {
        None
    };
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::LossDistribution,
        title: if lang == "ja" {
            format!(
                "損失分布 / テール分位（{horizon_lbl} VaR・ES）— {}",
                run.scope_label
            )
        } else {
            format!(
                "Loss Distribution & Tail Quantiles ({horizon_lbl} VaR / ES) — {}",
                run.scope_label
            )
        },
        subtitle: req
            .clone()
            .unwrap_or_else(|| format!("Horizon: {horizon_lbl} · Reporting currency: {ccy}")),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [0.0, (max_v * 1.2).max(0.05)],
        aggregation: "tail_quantiles".to_string(),
        precision: 2,
        ordering: "severity_asc".to_string(),
        color_semantics: "tail_loss".to_string(),
        selected_id: None,
        series: if pts.is_empty() {
            Vec::new()
        } else {
            vec![ChartSeries {
                id: "tail_quantiles".to_string(),
                label: format!("Tail Quantiles ({horizon_lbl})"),
                unit: "pct".to_string(),
                color_role: "loss".to_string(),
                points: pts,
            }]
        },
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec!["Metric".into(), "Loss (%)".into(), format!("Loss ({ccy})")],
        table_rows: rows,
        warnings: run.warnings.clone(),
        data_requirement: req,
        provenance: prov,
        deep_link_path,
    }
}

/// Real NAV & Drawdown history chart strictly backed by recorded dated portfolio snapshots
/// (`payload["performance"]["nav_history"]`). NEVER substitutes VaR/ES quantiles or synthetic backcasts!
fn build_nav_drawdown_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut nav_pts = Vec::new();
    let mut dd_pts = Vec::new();
    let mut rows = Vec::new();
    let mut min_dd = 0.0_f64;

    if let Some(hist) = run
        .payload
        .get("performance")
        .and_then(|p| p.get("nav_history"))
        .and_then(Value::as_array)
    {
        if hist.len() >= 2 {
            for pt in hist {
                let d_str = pt.get("date").and_then(Value::as_str).unwrap_or("");
                let nav_raw = pt.get("nav").and_then(Value::as_f64);
                let dd = pt.get("drawdown").and_then(Value::as_f64).unwrap_or(0.0);
                if d_str.is_empty() || nav_raw.is_none() {
                    continue;
                }
                let nav_v = nav_raw
                    .and_then(|v| translate_run_amount(run, v, ccy).map(|(tr, _, _)| tr))
                    .or(nav_raw)
                    .unwrap_or(0.0);
                min_dd = min_dd.min(dd);
                nav_pts.push(ChartDataPoint {
                    id: d_str.to_string(),
                    label: d_str.to_string(),
                    value: nav_v,
                    secondary_value: Some(dd),
                    pct_value: Some(dd),
                    category: Some("recorded_snapshot".to_string()),
                    color_role: "accent".to_string(),
                    detail: Some(format!(
                        "{} · DD {:+.2}%",
                        format_money(nav_v, ccy),
                        dd * 100.0
                    )),
                    infeasible: false,
                    is_reference: false,
                });
                dd_pts.push(ChartDataPoint {
                    id: format!("dd_{d_str}"),
                    label: d_str.to_string(),
                    value: dd,
                    secondary_value: Some(nav_v),
                    pct_value: Some(dd),
                    category: Some("drawdown".to_string()),
                    color_role: "loss".to_string(),
                    detail: Some(format!("{:+.2}%", dd * 100.0)),
                    infeasible: false,
                    is_reference: false,
                });
                rows.push(vec![
                    d_str.to_string(),
                    format_money(nav_v, ccy),
                    format!("{:+.2}%", dd * 100.0),
                ]);
            }
        }
    }

    let req = if nav_pts.len() < 2 {
        Some(if lang == "ja" {
            "実際のNAVおよびドローダウン推移を表示するには、保有数量・評価価格・為替レートを含む日付付きスナップショットが2時点以上必要です（現在の保有数からの合成バックキャストは生成しません）。".to_string()
        } else {
            "Save at least two dated portfolio snapshots (with units, prices, and FX) to display real NAV and drawdown history. Nami never fabricates synthetic backcast series from current units.".to_string()
        })
    } else {
        None
    };

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::NavDrawdown,
        title: if lang == "ja" {
            format!("NAV & ドローダウン推移 — {}", run.scope_label)
        } else {
            format!("NAV & Drawdown History — {}", run.scope_label)
        },
        subtitle: req.clone().unwrap_or_else(|| {
            format!(
                "{} recorded snapshots · Max DD {:+.2}% · {ccy}",
                nav_pts.len(),
                min_dd * 100.0
            )
        }),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "reporting_and_pct".to_string(),
        value_domain: if nav_pts.len() < 2 {
            [0.0, 0.0]
        } else {
            [min_dd.min(-0.01), 0.0]
        },
        aggregation: if nav_pts.len() < 2 {
            "insufficient_recorded_snapshots".to_string()
        } else {
            "recorded_snapshot_timeseries".to_string()
        },
        precision: 2,
        ordering: "date_asc".to_string(),
        color_semantics: "nav_and_drawdown".to_string(),
        selected_id: None,
        series: if nav_pts.len() < 2 {
            Vec::new()
        } else {
            vec![
                ChartSeries {
                    id: "nav_history".to_string(),
                    label: format!("NAV ({ccy})"),
                    unit: ccy.to_string(),
                    color_role: "accent".to_string(),
                    points: nav_pts,
                },
                ChartSeries {
                    id: "drawdown".to_string(),
                    label: "Drawdown (%)".to_string(),
                    unit: "pct".to_string(),
                    color_role: "loss".to_string(),
                    points: dd_pts,
                },
            ]
        },
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec!["Date".into(), format!("NAV ({ccy})"), "Drawdown (%)".into()],
        table_rows: rows,
        warnings: run.warnings.clone(),
        data_requirement: req,
        provenance: prov,
        deep_link_path,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateAnalysisRunInput {
    #[serde(default)]
    pub analysis_id: Option<String>,
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub scenario_key: Option<String>,
    #[serde(default)]
    pub scenario_text: Option<String>,
    #[serde(default)]
    pub factor_shocks: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    #[serde(default)]
    pub analysis_kind: Option<AnalysisKind>,
    #[serde(default)]
    pub branch_label: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
}

/// Create and persist a new immutable, user-scoped `AnalysisRunRecord` + thread anchor.
pub async fn create_analysis_run(
    state: &AppState,
    owner_id: &str,
    input: CreateAnalysisRunInput,
) -> std::result::Result<AnalysisRunRecord, ApiError> {
    let lang = input.language.as_deref().unwrap_or("en");
    let kind = input.analysis_kind.unwrap_or(AnalysisKind::Stress);

    let (
        scope_label,
        selector_used,
        resolved_positions,
        risk_portfolio,
        nav_reporting,
        reporting_currency,
        fx_rates_to_reporting,
        fx_snapshot,
        effective_pricing_date,
        effective_fx_date,
        run_manifest,
        coverage,
        mut warnings,
        valuation_opt,
        data_complete,
        excluded_balance_count,
    ) = if let Some(ref sel) = input.selector {
        let mut eff_sel = sel.clone();
        if let Some(ref ccy) = input.reporting_currency {
            eff_sel.reporting_currency = Some(ccy.to_ascii_uppercase());
        }
        if eff_sel.as_of_date.is_none() {
            eff_sel.as_of_date = input.as_of_date;
        }
        let (resolved, val) =
            Box::pin(evaluate_selector_mtm(state, &eff_sel, HashMap::new())).await?;
        let risk_pf = risk_portfolio_from_valuation(&val, input.benchmark.clone())?;
        let fx_target_date = eff_sel.as_of_date.or_else(|| {
            val.run_manifest
                .as_ref()
                .and_then(|m| m.effective_fx_date.as_deref())
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        });
        let (fx_tbl, fx_snap, resolved_fx_date) = Box::pin(resolve_dated_fx_snapshot(
            state,
            &val.reporting_currency,
            fx_target_date,
            Some(&val.fx_rates_to_reporting),
            Some(&val.fx_dates_by_currency),
        ))
        .await;
        let px_date = val
            .run_manifest
            .as_ref()
            .and_then(|m| m.effective_pricing_date.clone())
            .or_else(|| Some(val.as_of_date.clone()));
        let fx_date = resolved_fx_date
            .or_else(|| {
                val.run_manifest
                    .as_ref()
                    .and_then(|m| m.effective_fx_date.clone())
            })
            .or_else(|| Some(val.as_of_date.clone()));
        let pos_vec = resolved.items.iter().map(|i| i.position.clone()).collect();
        let complete = val.data_complete && !val.valuation_unresolved;
        let excl_cnt = val.excluded_snapshot_balance_count;
        (
            resolved.scope_label,
            eff_sel,
            pos_vec,
            risk_pf,
            Some(val.nav),
            val.reporting_currency.clone(),
            fx_tbl,
            Some(fx_snap),
            px_date,
            fx_date,
            val.run_manifest.clone(),
            Some(val.coverage.clone()),
            val.warnings.clone(),
            Some(val),
            Some(complete),
            excl_cnt,
        )
    } else if let Some(ref h) = input.portfolio_holdings {
        let name = input
            .portfolio_name
            .clone()
            .unwrap_or_else(|| "Custom Portfolio".to_string());
        let pf = Portfolio::new("custom", &name, h.clone(), input.benchmark.clone())
            .map_err(map_free_engine_error)?;
        let ccy = input
            .reporting_currency
            .clone()
            .unwrap_or_else(|| "USD".to_string())
            .to_ascii_uppercase();
        let (fx_tbl, fx_snap, resolved_fx_date) = Box::pin(resolve_dated_fx_snapshot(
            state,
            &ccy,
            input.as_of_date,
            None,
            None,
        ))
        .await;
        let d_str = input
            .as_of_date
            .unwrap_or_else(latest_market_date)
            .format("%Y-%m-%d")
            .to_string();
        let fx_date = resolved_fx_date.or_else(|| Some(d_str.clone()));
        let mut init_warnings = Vec::new();
        if fx_snap.has_mismatched_closes {
            init_warnings.push(
                "FX snapshot contains mismatched leg observation dates; inspect FX provenance before cross-currency comparison."
                    .to_string(),
            );
        }
        if fx_snap.has_stale_or_missing_legs {
            init_warnings.push(
                "One or more FX legs were stale or unavailable; missing legs fail closed rather than substituting sample rates."
                    .to_string(),
            );
        }
        (
            name,
            UnifiedPortfolioSelector {
                reporting_currency: Some(ccy.clone()),
                as_of_date: input.as_of_date,
                ..Default::default()
            },
            Vec::new(),
            pf,
            input.portfolio_nav,
            ccy,
            fx_tbl,
            Some(fx_snap),
            Some(d_str),
            fx_date,
            None,
            None,
            init_warnings,
            None,
            Some(true),
            0,
        )
    } else {
        return Err(ApiError::bad_request(
            "Provide either a saved portfolio/group selector or inline portfolio_holdings.",
        ));
    };

    let (scenario_key, scenario_label, base_shocks) =
        if let Some(ref explicit) = input.factor_shocks {
            (
                input
                    .scenario_key
                    .clone()
                    .unwrap_or_else(|| "custom_shocks".to_string()),
                input
                    .scenario_text
                    .clone()
                    .unwrap_or_else(|| "Custom Factor Shocks".to_string()),
                explicit.clone(),
            )
        } else {
            let hint = input
                .scenario_key
                .as_deref()
                .or(input.scenario_text.as_deref())
                .unwrap_or("ai_capex_unwind");
            let (k, l, s) = preset_stress_shocks(hint);
            (k.to_string(), l.to_string(), s)
        };

    let eval_date = input.as_of_date;
    // Compute stress P&L first so `ScenarioSingleFlight`'s bounded book-model cache warms once,
    // then `compute_book_risk_analytics` hits the cached fitted betas directly without double regression!
    let outcome = Box::pin(evaluate_shocks_for_portfolio(
        &state.deps,
        &risk_portfolio,
        &base_shocks,
        None,
        false,
        4.0,
        eval_date,
    ))
    .await
    .map_err(map_free_engine_error)?;

    let risk_analytics: Option<RiskAnalyticsResponse> = Box::pin(compute_book_risk_analytics(
        &state.deps,
        &risk_portfolio,
        &reporting_currency,
        eval_date,
        valuation_opt.as_ref(),
        4.0,
    ))
    .await
    .ok();

    let performance_opt = if input.selector.is_some() {
        Box::pin(compute_selector_performance(state, &selector_used))
            .await
            .ok()
    } else {
        None
    };

    let mut factor_units = IndexMap::new();
    for k in base_shocks.keys() {
        let u = factor_by_name(k)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        factor_units.insert(k.clone(), u.to_string());
    }

    let analysis_id = input
        .analysis_id
        .unwrap_or_else(|| make_opaque_id("an", &format!("{owner_id}:{scope_label}")));
    let run_id = make_opaque_id("anrun", &format!("{analysis_id}:{scenario_key}"));
    let pin_hash = compute_input_pin_hash(
        &risk_portfolio.holdings,
        &base_shocks,
        effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &reporting_currency,
        kind,
    );

    if let Some(ref val) = valuation_opt {
        if val.valuation_unresolved {
            warnings.push(
                "Unresolved household aggregation overlap detected; reconcile lineage before relying on totals.".to_string(),
            );
        }
    }

    let payload = json!({
        "scenario_key": scenario_key,
        "scenario_label": scenario_label,
        "portfolio_pnl": outcome.pnl,
        "ticker_betas_rel": outcome.ticker_betas_rel,
        "shrinkage_delta": outcome.shrinkage_delta,
        "risk_analytics": risk_analytics,
        "valuation_positions": valuation_opt.as_ref().map(|v| &v.positions),
        "performance": performance_opt,
        "valuation_unresolved": valuation_opt.as_ref().map(|v| v.valuation_unresolved).unwrap_or(false),
    });

    let branch_label = input
        .branch_label
        .unwrap_or_else(|| format!("Original ({scenario_label})"));

    let mut run = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: analysis_id.clone(),
        parent_run_id: None,
        owner_id: owner_id.to_string(),
        branch_label,
        operation_kind: AnalysisOperationKind::Origin,
        analysis_kind: kind,
        scope_label: scope_label.clone(),
        selector: selector_used,
        resolved_positions,
        holdings_weights: risk_portfolio.holdings.clone(),
        holdings_basis: run_manifest
            .as_ref()
            .map(|m| m.holdings_basis.clone())
            .unwrap_or_else(|| {
                if valuation_opt.is_some() {
                    "actual_units".to_string()
                } else {
                    "hypothetical_weights".to_string()
                }
            }),
        nav_reporting,
        reporting_currency: reporting_currency.clone(),
        fx_rates_to_reporting,
        fx_snapshot,
        request_id: None,
        request_fingerprint: None,
        data_complete,
        excluded_balance_count,
        requested_as_of_date: eval_date.map(|d| d.format("%Y-%m-%d").to_string()),
        effective_pricing_date,
        effective_fx_date,
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: Some(false),
        horizon_label: "1M (4W)".to_string(),
        benchmark_ticker: input.benchmark.or(risk_portfolio.benchmark.clone()),
        factor_shocks: base_shocks,
        factor_units,
        locked_factors: input.locked_factors,
        assumptions_summary: vec![
            format!("Scenario: {scenario_label}"),
            format!("Reporting currency: {reporting_currency}"),
        ],
        assumption_diff: Vec::new(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: pin_hash,
        run_manifest,
        coverage,
        warnings,
        payload,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };

    let wf_chart = build_chart_spec_for_run(
        &run,
        AnalysisChartType::PnlWaterfall,
        None,
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    let scatter_chart = build_chart_spec_for_run(
        &run,
        AnalysisChartType::RiskVsCapitalScatter,
        None,
        None,
        None,
        None,
        lang,
        &[],
    );
    run.default_chart_id = Some(wf_chart.chart_id.clone());
    run.charts = vec![wf_chart, scatter_chart];

    save_and_cache_run(state, &run).await?;

    // Create or atomically update durable cross-client thread (serialized per analysis_id)
    let lock = state
        .analysis_review_cache
        .thread_lock(owner_id, &analysis_id);
    let _guard = lock.lock().await;
    let existing_thread = state
        .store
        .get_analysis_thread(owner_id, &analysis_id)
        .await
        .map_err(map_store_error)?;
    if let Some(mut t) = existing_thread {
        let exp = t.version;
        t.active_run_id = run.run_id.clone();
        t.active_chart_id = run.default_chart_id.clone();
        t.active_currency = run.reporting_currency.clone();
        if !t.run_ids.contains(&run.run_id) {
            t.run_ids.push(run.run_id.clone());
        }
        state
            .store
            .save_analysis_thread(&t, Some(exp))
            .await
            .map_err(map_store_error)?;
    } else {
        let t = AnalysisThreadRecord {
            analysis_id: analysis_id.clone(),
            owner_id: owner_id.to_string(),
            title: format!("{scope_label} · {scenario_label}"),
            language: lang.to_string(),
            active_run_id: run.run_id.clone(),
            active_chart_id: run.default_chart_id.clone(),
            active_currency: run.reporting_currency.clone(),
            run_ids: vec![run.run_id.clone()],
            turns: Vec::new(),
            comparisons: Vec::new(),
            version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        state
            .store
            .save_analysis_thread(&t, None)
            .await
            .map_err(map_store_error)?;
    }
    Ok(run)
}

/// Branch a specified immutable parent run with validated native-unit factor overrides/deltas,
/// leaving the parent completely untouched.
#[allow(clippy::too_many_arguments)]
pub async fn branch_stress_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    branch_stress_run_inner(
        state,
        owner_id,
        parent,
        factor_overrides,
        factor_deltas,
        new_locks,
        complete_unspecified,
        branch_label,
        operation_kind,
        lang,
        None,
        None,
    )
    .await
}

/// Branch a specified immutable parent run with an explicit idempotency `request_id`.
/// Reusing the same `request_id` with identical inputs returns the existing child; reusing it
/// with different financial inputs returns `409 Conflict`.
#[allow(clippy::too_many_arguments)]
pub async fn branch_stress_run_with_request_id(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
    request_id: Option<&str>,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    branch_stress_run_inner(
        state,
        owner_id,
        parent,
        factor_overrides,
        factor_deltas,
        new_locks,
        complete_unspecified,
        branch_label,
        operation_kind,
        lang,
        request_id,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn branch_stress_run_inner(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
    request_id: Option<&str>,
    request_fingerprint_override: Option<&str>,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    let req_fp = match request_fingerprint_override {
        Some(fp) => fp.to_string(),
        None => compute_request_fingerprint(
            "branch",
            &parent.run_id,
            None,
            factor_overrides,
            factor_deltas,
            new_locks,
            complete_unspecified,
            None,
            &[],
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
        ),
    };
    if let Some(existing) =
        resolve_idempotent_or_conflict(state, owner_id, &parent.analysis_id, request_id, &req_fp)
            .await?
    {
        let diff = existing.assumption_diff.clone();
        return Ok((existing, diff));
    }
    let mut next_shocks = parent.factor_shocks.clone();
    let mut locks = parent.locked_factors.clone();
    for l in new_locks {
        let u = l.trim().to_ascii_uppercase();
        if !u.is_empty() && !locks.iter().any(|x| x.eq_ignore_ascii_case(&u)) {
            locks.push(u);
        }
    }

    let mut diff_rows = Vec::new();
    for (fk, &val) in factor_overrides {
        let fku = fk.trim().to_ascii_uppercase();
        if factor_by_name(&fku).is_none() {
            return Err(ApiError::unprocessable(format!(
                "Unsupported factor '{fku}' not present in live FACTORS registry."
            )));
        }
        let before = parent.factor_shocks.get(&fku).copied();
        next_shocks.insert(fku.clone(), val);
        let unit = factor_by_name(&fku)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        diff_rows.push(AssumptionDiffRow {
            key: fku.clone(),
            label: factor_by_name(&fku)
                .map(|f| f.display_name.to_string())
                .unwrap_or_else(|| fku.clone()),
            unit: unit.to_string(),
            before,
            after: Some(val),
            delta: Some(val - before.unwrap_or(0.0)),
            before_display: before
                .map(|b| format_factor_val(&fku, b))
                .unwrap_or_else(|| "0 (unset)".to_string()),
            after_display: format_factor_val(&fku, val),
            locked: locks.iter().any(|x| x.eq_ignore_ascii_case(&fku)),
            source: "override".to_string(),
        });
    }
    for (fk, &delta) in factor_deltas {
        let fku = fk.trim().to_ascii_uppercase();
        if factor_by_name(&fku).is_none() {
            return Err(ApiError::unprocessable(format!(
                "Unsupported factor '{fku}' not present in live FACTORS registry."
            )));
        }
        let before = next_shocks.get(&fku).copied().unwrap_or(0.0);
        let after = before + delta;
        next_shocks.insert(fku.clone(), after);
        let unit = factor_by_name(&fku)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        diff_rows.push(AssumptionDiffRow {
            key: fku.clone(),
            label: factor_by_name(&fku)
                .map(|f| f.display_name.to_string())
                .unwrap_or_else(|| fku.clone()),
            unit: unit.to_string(),
            before: Some(before),
            after: Some(after),
            delta: Some(delta),
            before_display: format_factor_val(&fku, before),
            after_display: format_factor_val(&fku, after),
            locked: locks.iter().any(|x| x.eq_ignore_ascii_case(&fku)),
            source: "incremental_delta".to_string(),
        });
    }

    let pf = Portfolio::new(
        &parent.run_id,
        &parent.scope_label,
        parent.holdings_weights.clone(),
        parent.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;
    let pinned_date = parent
        .requested_as_of_date
        .as_deref()
        .or(parent.effective_pricing_date.as_deref())
        .or(parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &next_shocks,
        None,
        complete_unspecified,
        4.0,
        pinned_date,
    )
    .await
    .map_err(map_free_engine_error)?;

    let mut factor_units = parent.factor_units.clone();
    for k in next_shocks.keys() {
        let u = factor_by_name(k)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        factor_units.insert(k.clone(), u.to_string());
    }

    let run_id = make_opaque_id("anrun", &format!("{}:branch", parent.run_id));
    let pin_hash = compute_input_pin_hash(
        &parent.holdings_weights,
        &next_shocks,
        parent.effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &parent.reporting_currency,
        parent.analysis_kind,
    );

    let mut next_payload = parent.payload.clone();
    if let Some(obj) = next_payload.as_object_mut() {
        obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
        obj.insert(
            "ticker_betas_rel".to_string(),
            json!(outcome.ticker_betas_rel),
        );
    }

    let mut child = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: parent.analysis_id.clone(),
        parent_run_id: Some(parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label,
        operation_kind,
        analysis_kind: parent.analysis_kind,
        scope_label: parent.scope_label.clone(),
        selector: parent.selector.clone(),
        resolved_positions: parent.resolved_positions.clone(),
        holdings_weights: parent.holdings_weights.clone(),
        holdings_basis: parent.holdings_basis.clone(),
        nav_reporting: parent.nav_reporting,
        reporting_currency: parent.reporting_currency.clone(),
        fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
        fx_snapshot: parent.fx_snapshot.clone(),
        request_id: request_id.map(str::to_string),
        request_fingerprint: request_id.map(|_| req_fp.clone()),
        data_complete: parent.data_complete,
        excluded_balance_count: parent.excluded_balance_count,
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: Some(complete_unspecified),
        horizon_label: parent.horizon_label.clone(),
        benchmark_ticker: parent.benchmark_ticker.clone(),
        factor_shocks: next_shocks,
        factor_units,
        locked_factors: locks,
        assumptions_summary: diff_rows
            .iter()
            .map(|d| format!("{}: {} → {}", d.key, d.before_display, d.after_display))
            .collect(),
        assumption_diff: diff_rows.clone(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: parent.seed.clone(),
        sampler_version: parent.sampler_version.clone(),
        seed_exact: parent.seed_exact,
        cache_key: None,
        input_pin_hash: pin_hash,
        run_manifest: parent.run_manifest.clone(),
        coverage: parent.coverage.clone(),
        warnings: parent.warnings.clone(),
        payload: next_payload,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };

    let wf = build_chart_spec_for_run(
        &child,
        AnalysisChartType::PnlWaterfall,
        None,
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    let cmp = build_chart_spec_for_run(
        &child,
        AnalysisChartType::ScenarioComparison,
        None,
        None,
        None,
        None,
        lang,
        &[parent.clone(), child.clone()],
    );
    child.default_chart_id = Some(cmp.chart_id.clone());
    child.charts = vec![cmp, wf];

    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok((child, diff_rows))
}

fn build_axis_steps(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    let s = step.abs().max(0.5);
    let mut vals = Vec::new();
    let mut cur = lo;
    while cur <= hi + 1e-6 && vals.len() < 7 {
        vals.push((cur * 100.0).round() / 100.0);
        cur += s;
    }
    if vals.is_empty() {
        vals.push(lo);
    }
    vals
}

fn pct_to_native_shock(factor: &str, pct_points: f64) -> f64 {
    let unit = factor_by_name(factor)
        .map(|f| f.unit)
        .unwrap_or(FactorReturnUnit::SimpleReturn);
    match unit {
        FactorReturnUnit::LogReturn => (1.0 + pct_points / 100.0).max(0.05).ln(),
        FactorReturnUnit::YieldChange => pct_points / 10_000.0,
        FactorReturnUnit::SimpleReturn => pct_points / 100.0,
    }
}

/// Generate a bounded `<= 7×7` exact-repriced two-factor sensitivity heatmap as a child run.
#[allow(clippy::too_many_arguments)]
pub async fn generate_sensitivity_heatmap_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    x_factor: &str,
    x_range_pct: (f64, f64, f64),
    y_factor: &str,
    y_range_pct: (f64, f64, f64),
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, AnalysisChartSpec), ApiError> {
    let xf = x_factor.trim().to_ascii_uppercase();
    let yf = y_factor.trim().to_ascii_uppercase();
    let Some(xm) = factor_by_name(&xf) else {
        return Err(ApiError::unprocessable(format!(
            "Unsupported X factor '{xf}'."
        )));
    };
    let Some(ym) = factor_by_name(&yf) else {
        return Err(ApiError::unprocessable(format!(
            "Unsupported Y factor '{yf}'."
        )));
    };

    let x_pcts = build_axis_steps(x_range_pct.0, x_range_pct.1, x_range_pct.2);
    let y_pcts = build_axis_steps(y_range_pct.0, y_range_pct.1, y_range_pct.2);
    let x_native: Vec<f64> = x_pcts
        .iter()
        .map(|&p| pct_to_native_shock(&xf, p))
        .collect();
    let y_native: Vec<f64> = y_pcts
        .iter()
        .map(|&p| pct_to_native_shock(&yf, p))
        .collect();
    let x_labels: Vec<String> = x_pcts.iter().map(|&p| format!("{p:+.0}%")).collect();
    let y_labels: Vec<String> = y_pcts.iter().map(|&p| format!("{p:+.0}%")).collect();

    let pf = Portfolio::new(
        &parent.run_id,
        &parent.scope_label,
        parent.holdings_weights.clone(),
        parent.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;
    let pinned_date = parent
        .requested_as_of_date
        .as_deref()
        .or(parent.effective_pricing_date.as_deref())
        .or(parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let (factor_date, grid_pnls) = evaluate_two_factor_grid_for_portfolio(
        &state.deps,
        &pf,
        &parent.factor_shocks,
        None,
        &xf,
        &x_native,
        &yf,
        &y_native,
        4.0,
        pinned_date,
    )
    .await
    .map_err(map_free_engine_error)?;

    let ref_x = parent.factor_shocks.get(&xf).copied().unwrap_or(0.0);
    let ref_y = parent.factor_shocks.get(&yf).copied().unwrap_or(0.0);
    let ref_col = x_native
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - ref_x).abs().total_cmp(&(b.1 - ref_x).abs()))
        .map(|(i, _)| i);
    let ref_row = y_native
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - ref_y).abs().total_cmp(&(b.1 - ref_y).abs()))
        .map(|(i, _)| i);
    let nearest_cell = ref_row.zip(ref_col);
    let parent_exact_on_grid = nearest_cell.is_some_and(|(rr, cc)| {
        (x_native[cc] - ref_x).abs() <= 1e-4 && (y_native[rr] - ref_y).abs() <= 1e-4
    });
    let parent_baseline_pnl_pct = parent
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64);
    let parent_baseline_pnl_reporting =
        parent_baseline_pnl_pct.and_then(|bp| parent.nav_reporting.map(|n| bp * n));

    let mut cells = Vec::with_capacity(grid_pnls.len());
    let mut worst_idx = 0_usize;
    let mut best_idx = 0_usize;
    let mut min_pnl = f64::INFINITY;
    let mut max_pnl = f64::NEG_INFINITY;

    for (idx, (ri, ci, pnl)) in grid_pnls.into_iter().enumerate() {
        let p_tot = pnl.total_pnl;
        if p_tot < min_pnl {
            min_pnl = p_tot;
            worst_idx = idx;
        }
        if p_tot > max_pnl {
            max_pnl = p_tot;
            best_idx = idx;
        }
        let top_drv = pnl
            .by_ticker_total
            .iter()
            .min_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, &v)| (k.clone(), v));
        let is_near = nearest_cell == Some((ri, ci));
        let is_exact = is_near && parent_exact_on_grid;
        cells.push(SensitivityHeatmapCell {
            row_idx: ri,
            col_idx: ci,
            x_factor: xf.clone(),
            x_shock_native: x_native[ci],
            x_label: x_labels[ci].clone(),
            y_factor: yf.clone(),
            y_shock_native: y_native[ri],
            y_label: y_labels[ri].clone(),
            pnl_pct: p_tot,
            pnl_reporting: parent.nav_reporting.map(|n| p_tot * n),
            top_driver_ticker: top_drv.as_ref().map(|(k, _)| k.clone()),
            top_driver_pnl_pct: top_drv.map(|(_, v)| v),
            holding_impacts_pct: pnl.by_ticker_total,
            is_reference: is_near,
            is_exact_parent: is_exact,
            is_nearest_parent: is_near && !is_exact,
            is_worst: false,
            is_best: false,
        });
    }
    if let Some(w) = cells.get_mut(worst_idx) {
        w.is_worst = true;
    }
    if let Some(b) = cells.get_mut(best_idx) {
        b.is_best = true;
    }

    let worst = &cells[worst_idx];
    let best = &cells[best_idx];
    let worst_money = worst
        .pnl_reporting
        .map(|v| format!(" ({})", format_signed_money(v, &parent.reporting_currency)))
        .unwrap_or_default();
    let baseline_note = if let Some(bp) = parent_baseline_pnl_pct {
        let bp_money = parent_baseline_pnl_reporting
            .map(|v| format!(" ({})", format_signed_money(v, &parent.reporting_currency)))
            .unwrap_or_default();
        if lang == "ja" {
            format!(
                " 親ベースライン（{} = {}, {} = {}）の実績損益は {:+.2}%{} です（グリッド上は{}）。",
                xf,
                format_factor_val(&xf, ref_x),
                yf,
                format_factor_val(&yf, ref_y),
                bp * 100.0,
                bp_money,
                if parent_exact_on_grid {
                    "厳密一致"
                } else {
                    "最近傍グリッド点のみ表示"
                }
            )
        } else {
            format!(
                " True parent baseline ({} = {}, {} = {}) is {:+.2}%{} ({}).",
                xf,
                format_factor_val(&xf, ref_x),
                yf,
                format_factor_val(&yf, ref_y),
                bp * 100.0,
                bp_money,
                if parent_exact_on_grid {
                    "exact grid match"
                } else {
                    "nearest grid point marked separately"
                }
            )
        }
    } else {
        String::new()
    };
    let worst_explanation = if lang == "ja" {
        format!(
            "最悪セルは {} = {}、{} = {} でポートフォリオ損益 {:+.2}%{} です（最大寄与銘柄: {} {:+.2}%）。その他ショックは {} から固定されています。{}",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label,
            baseline_note
        )
    } else {
        format!(
            "Worst cell is {} = {} and {} = {} with portfolio P&L {:+.2}%{} (largest single-holding drag: {} {:+.2}%). All other shocks remain fixed from {}.{}",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label,
            baseline_note
        )
    };

    let grid = SensitivityHeatmapGrid {
        parent_run_id: parent.run_id.clone(),
        x_factor: xf.clone(),
        x_factor_label: xm.display_name.to_string(),
        x_unit: xm.unit.as_str().to_string(),
        x_steps_label: x_labels.clone(),
        x_steps_native: x_native,
        y_factor: yf.clone(),
        y_factor_label: ym.display_name.to_string(),
        y_unit: ym.unit.as_str().to_string(),
        y_steps_label: y_labels.clone(),
        y_steps_native: y_native,
        cells: cells.clone(),
        reference_cell: if parent_exact_on_grid {
            nearest_cell
        } else {
            None
        },
        nearest_grid_cell: nearest_cell,
        parent_exact_on_grid,
        parent_baseline_pnl_pct,
        parent_baseline_pnl_reporting,
        parent_x_shock_native: Some(ref_x),
        parent_y_shock_native: Some(ref_y),
        parent_x_label: Some(format_factor_val(&xf, ref_x)),
        parent_y_label: Some(format_factor_val(&yf, ref_y)),
        worst_cell: (worst.row_idx, worst.col_idx),
        best_cell: (best.row_idx, best.col_idx),
        worst_cell_explanation: worst_explanation.clone(),
        base_fixed_shocks: parent.factor_shocks.clone(),
    };

    let run_id = make_opaque_id("anrun", &format!("{}:heatmap:{xf}:{yf}", parent.run_id));
    let chart_id = make_opaque_id("ch", &format!("{run_id}:heatmap"));
    let deep_link_path = format!(
        "/?analysis={}&run={}&chart={}",
        parent.analysis_id, run_id, chart_id
    );

    let mut cell_lookup: HashMap<(usize, usize), &SensitivityHeatmapCell> =
        HashMap::with_capacity(cells.len());
    for c in &cells {
        cell_lookup.insert((c.row_idx, c.col_idx), c);
    }
    let mut table_columns = vec![format!("{yf} \\ {xf}")];
    table_columns.extend(x_labels.clone());
    let mut table_rows = Vec::with_capacity(y_labels.len());
    for (ri, ylbl) in y_labels.iter().enumerate() {
        let mut r = vec![ylbl.clone()];
        for ci in 0..x_labels.len() {
            let txt = cell_lookup
                .get(&(ri, ci))
                .map(|c| {
                    let mark = if c.is_worst {
                        " [WORST]"
                    } else if c.is_exact_parent {
                        " [PARENT]"
                    } else if c.is_nearest_parent {
                        " [NEAREST]"
                    } else {
                        ""
                    };
                    format!("{:+.2}%{mark}", c.pnl_pct * 100.0)
                })
                .unwrap_or_else(|| "—".to_string());
            r.push(txt);
        }
        table_rows.push(r);
    }

    let mut child = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: parent.analysis_id.clone(),
        parent_run_id: Some(parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label: format!("Heatmap ({xf} × {yf})"),
        operation_kind: AnalysisOperationKind::Branch,
        analysis_kind: AnalysisKind::SensitivityHeatmap,
        scope_label: parent.scope_label.clone(),
        selector: parent.selector.clone(),
        resolved_positions: parent.resolved_positions.clone(),
        holdings_weights: parent.holdings_weights.clone(),
        holdings_basis: parent.holdings_basis.clone(),
        nav_reporting: parent.nav_reporting,
        reporting_currency: parent.reporting_currency.clone(),
        fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
        fx_snapshot: parent.fx_snapshot.clone(),
        request_id: None,
        request_fingerprint: None,
        data_complete: parent.data_complete,
        excluded_balance_count: parent.excluded_balance_count,
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(factor_date.clone()),
        effective_factor_observation_end: Some(factor_date),
        completion_enabled: Some(false),
        horizon_label: parent.horizon_label.clone(),
        benchmark_ticker: parent.benchmark_ticker.clone(),
        factor_shocks: parent.factor_shocks.clone(),
        factor_units: parent.factor_units.clone(),
        locked_factors: parent.locked_factors.clone(),
        assumptions_summary: vec![
            format!(
                "2-Factor grid: {xf} ({}..{}) × {yf} ({}..{})",
                x_labels.first().unwrap_or(&String::new()),
                x_labels.last().unwrap_or(&String::new()),
                y_labels.first().unwrap_or(&String::new()),
                y_labels.last().unwrap_or(&String::new())
            ),
            worst_explanation.clone(),
        ],
        assumption_diff: Vec::new(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: compute_input_pin_hash(
            &parent.holdings_weights,
            &parent.factor_shocks,
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
            &parent.reporting_currency,
            AnalysisKind::SensitivityHeatmap,
        ),
        run_manifest: parent.run_manifest.clone(),
        coverage: parent.coverage.clone(),
        warnings: parent.warnings.clone(),
        payload: json!({
            "heatmap_cells_count": cells.len(),
            "worst_cell": worst,
            "best_cell": best,
            "portfolio_pnl": parent.payload.get("portfolio_pnl"),
            "risk_analytics": parent.payload.get("risk_analytics"),
            "valuation_positions": parent.payload.get("valuation_positions"),
            "performance": parent.payload.get("performance"),
        }),
        default_chart_id: Some(chart_id.clone()),
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };

    let chart = AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: child.run_id.clone(),
        compared_run_ids: vec![parent.run_id.clone()],
        chart_type: AnalysisChartType::SensitivityHeatmap,
        title: if lang == "ja" {
            format!("2ファクター感応度ヒートマップ ({xf} × {yf})")
        } else {
            format!("Two-Factor Sensitivity Heatmap ({xf} × {yf})")
        },
        subtitle: worst_explanation,
        language: lang.to_string(),
        reporting_currency: child.reporting_currency.clone(),
        units: "pct_and_reporting".to_string(),
        value_domain: [min_pnl.min(-0.01), max_pnl.max(0.01)],
        aggregation: format!("{}x{}_exact_repriced_grid", y_labels.len(), x_labels.len()),
        precision: 2,
        ordering: "axis_ascending".to_string(),
        color_semantics: "diverging_pnl_heatmap".to_string(),
        selected_id: Some(format!("cell_{}_{}", worst.row_idx, worst.col_idx)),
        series: Vec::new(),
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: Some(grid),
        comparison_bridge: None,
        table_columns,
        table_rows,
        warnings: child.warnings.clone(),
        data_requirement: None,
        provenance: build_provenance(&child, &child.reporting_currency, false),
        deep_link_path,
    };
    child.charts = vec![chart.clone()];
    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok((child, chart))
}

/// Outcome of an explicit "Branch from cell" action on a sensitivity heatmap.
pub enum BranchCellOutcome {
    /// Created (or returned idempotently via `request_id`) exact child stress run.
    Branched {
        child: Box<AnalysisRunRecord>,
        diff: Vec<AssumptionDiffRow>,
        idempotent_hit: bool,
    },
    /// One or both grid axes are locked on the parent run and were not explicitly listed in `scoped_unlock_factors`.
    LockedAxes {
        locked_axes: Vec<String>,
        cell: Box<SensitivityHeatmapCell>,
    },
}

/// Explicitly branch a single child Stress run from a stored sensitivity heatmap cell `(row_idx, col_idx)`.
#[allow(clippy::too_many_arguments)]
pub async fn branch_from_heatmap_cell(
    state: &AppState,
    owner_id: &str,
    heatmap_run: &AnalysisRunRecord,
    row_idx: usize,
    col_idx: usize,
    scoped_unlock_factors: &[String],
    request_id: Option<&str>,
    lang: &str,
) -> std::result::Result<BranchCellOutcome, ApiError> {
    let req_fp = compute_request_fingerprint(
        "branch_from_cell",
        &heatmap_run.run_id,
        None,
        &IndexMap::new(),
        &IndexMap::new(),
        &heatmap_run.locked_factors,
        false,
        Some((row_idx, col_idx)),
        scoped_unlock_factors,
        heatmap_run.effective_pricing_date.as_deref(),
        heatmap_run.effective_factor_date.as_deref(),
    );
    if let Some(existing) = resolve_idempotent_or_conflict(
        state,
        owner_id,
        &heatmap_run.analysis_id,
        request_id,
        &req_fp,
    )
    .await?
    {
        let diff = existing.assumption_diff.clone();
        return Ok(BranchCellOutcome::Branched {
            child: Box::new(existing),
            diff,
            idempotent_hit: true,
        });
    }

    let hm = heatmap_run
        .charts
        .iter()
        .find_map(|c| c.heatmap.as_ref())
        .ok_or_else(|| {
            ApiError::bad_request(
                "Selected run does not contain a sensitivity heatmap grid to branch from.",
            )
        })?;
    let cell = hm
        .cells
        .iter()
        .find(|c| c.row_idx == row_idx && c.col_idx == col_idx)
        .cloned()
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "Cell ({row_idx}, {col_idx}) is out of range for this {}x{} heatmap.",
                hm.y_steps_label.len(),
                hm.x_steps_label.len()
            ))
        })?;

    let unlock_upper: Vec<String> = scoped_unlock_factors
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .collect();
    let mut blocked_locks: Vec<String> = Vec::new();
    for axis_fac in [&cell.x_factor, &cell.y_factor] {
        let is_locked = heatmap_run
            .locked_factors
            .iter()
            .any(|l| l.eq_ignore_ascii_case(axis_fac));
        let axis_changed = heatmap_run
            .factor_shocks
            .get(axis_fac)
            .map(|&v| {
                let target = if axis_fac == &cell.x_factor {
                    cell.x_shock_native
                } else {
                    cell.y_shock_native
                };
                (v - target).abs() > 1e-6
            })
            .unwrap_or(true);
        if is_locked
            && axis_changed
            && !unlock_upper
                .iter()
                .any(|u| u.eq_ignore_ascii_case(axis_fac) || u == "ALL" || u == "*")
        {
            blocked_locks.push(axis_fac.clone());
        }
    }
    if !blocked_locks.is_empty() {
        return Ok(BranchCellOutcome::LockedAxes {
            locked_axes: blocked_locks,
            cell: Box::new(cell),
        });
    }

    let mut overrides = IndexMap::new();
    overrides.insert(cell.x_factor.clone(), cell.x_shock_native);
    overrides.insert(cell.y_factor.clone(), cell.y_shock_native);

    let mut base_parent = heatmap_run.clone();
    base_parent.analysis_kind = AnalysisKind::Stress;
    let label = if lang == "ja" {
        format!(
            "セル分岐 ({}, {}): {} {}, {} {}",
            row_idx, col_idx, cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
        )
    } else {
        format!(
            "Cell Branch ({}, {}): {} {}, {} {}",
            row_idx, col_idx, cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
        )
    };
    let trimmed_req_id = request_id.map(str::trim).filter(|s| !s.is_empty());
    let (child, diff) = Box::pin(branch_stress_run_inner(
        state,
        owner_id,
        &base_parent,
        &overrides,
        &IndexMap::new(),
        &[],
        false,
        label,
        AnalysisOperationKind::Branch,
        lang,
        trimmed_req_id,
        Some(req_fp.as_str()),
    ))
    .await?;

    Ok(BranchCellOutcome::Branched {
        child: Box::new(child),
        diff,
        idempotent_hit: false,
    })
}

/// Upsert a persisted comparison view on an `AnalysisThreadRecord`, keeping the newest 30 views.
pub(crate) fn upsert_thread_comparison(
    thread: &mut AnalysisThreadRecord,
    mut view: PersistedComparisonView,
) {
    if let Some(slot) = thread
        .comparisons
        .iter_mut()
        .find(|c| c.comparison_id == view.comparison_id)
    {
        // Preserve durably saved previews on the same settings_version when a view refresh runs;
        // clear stale previews automatically when settings_version advances!
        if view.persisted_previews.is_empty() && slot.settings_version == view.settings_version {
            view.persisted_previews = std::mem::take(&mut slot.persisted_previews);
        }
        *slot = view;
    } else {
        thread.comparisons.push(view);
        if thread.comparisons.len() > 30 {
            let drop_n = thread.comparisons.len() - 30;
            thread.comparisons.drain(0..drop_n);
        }
    }
}

/// Durably persist an immutable `SizingPreviewRecord` into the dedicated owner-scoped
/// `analysis_previews` store collection so confirmations recover cleanly across process restarts
/// WITHOUT mutating `AnalysisThreadRecord` or bumping `thread.version` on read-only previews!
async fn persist_sizing_preview_durable(
    state: &AppState,
    _owner_id: &str,
    rec: &SizingPreviewRecord,
) {
    let _ = state.store.save_sizing_preview(rec).await;
}

/// Look up an immutable `SizingPreviewRecord` first in process-local cache, then in the
/// dedicated durable `analysis_previews` store collection, falling back to legacy embedded
/// `persisted_previews` on comparison views (strictly owner-scoped).
async fn lookup_sizing_preview_durable(
    state: &AppState,
    owner_id: &str,
    preview_id: &str,
    comparison_id_hint: Option<&str>,
) -> Option<SizingPreviewRecord> {
    if let Some(rec) = state
        .analysis_review_cache
        .get_sizing_preview(owner_id, preview_id)
    {
        return Some(rec);
    }
    if let Ok(Some(rec)) = state.store.get_sizing_preview(owner_id, preview_id).await {
        if rec.owner_id == owner_id {
            state.analysis_review_cache.put_sizing_preview(rec.clone());
            return Some(rec);
        }
    }
    let threads = state
        .store
        .list_analysis_threads(owner_id)
        .await
        .unwrap_or_default();
    for th in &threads {
        if th.owner_id != owner_id {
            continue;
        }
        for cmp_v in &th.comparisons {
            if let Some(cid) = comparison_id_hint {
                if cmp_v.comparison_id != cid {
                    continue;
                }
            }
            if let Some(rec) = cmp_v
                .persisted_previews
                .iter()
                .find(|p| p.preview_id == preview_id && p.owner_id == owner_id)
            {
                state.analysis_review_cache.put_sizing_preview(rec.clone());
                return Some(rec.clone());
            }
        }
    }
    // Fallback scan across all comparisons if comparison_id_hint didn't match
    if comparison_id_hint.is_some() {
        for th in &threads {
            if th.owner_id != owner_id {
                continue;
            }
            for cmp_v in &th.comparisons {
                if let Some(rec) = cmp_v
                    .persisted_previews
                    .iter()
                    .find(|p| p.preview_id == preview_id && p.owner_id == owner_id)
                {
                    state.analysis_review_cache.put_sizing_preview(rec.clone());
                    return Some(rec.clone());
                }
            }
        }
    }
    None
}

/// Outcome of an explicit, idempotent missing-matrix-cell completion ($0, no AI).
pub struct CompleteMatrixCellOutcome {
    pub child: Box<AnalysisRunRecord>,
    pub diff: Vec<AssumptionDiffRow>,
    pub idempotent_hit: bool,
}

/// Explicitly create (or deduplicate/reuse) the single missing cell in a 2×2 Portfolio × Shocks
/// comparison matrix by combining `portfolio_source`'s holdings with `shock_parent`'s shocks,
/// locks, and valuation basis. Strictly $0 and idempotent via `request_id` or matching signature.
#[allow(clippy::too_many_arguments)]
pub async fn complete_matrix_cell_run(
    state: &AppState,
    owner_id: &str,
    shock_parent: &AnalysisRunRecord,
    portfolio_source: &AnalysisRunRecord,
    request_id: Option<&str>,
    branch_label: Option<String>,
    lang: &str,
) -> std::result::Result<CompleteMatrixCellOutcome, ApiError> {
    let req_fp = compute_request_fingerprint(
        "complete_matrix_cell",
        &shock_parent.run_id,
        Some(&portfolio_source.run_id),
        &shock_parent.factor_shocks,
        &IndexMap::new(),
        &shock_parent.locked_factors,
        shock_parent.completion_enabled.unwrap_or(false),
        None,
        &[],
        shock_parent.effective_pricing_date.as_deref(),
        shock_parent.effective_factor_date.as_deref(),
    );
    if let Some(existing) = resolve_idempotent_or_conflict(
        state,
        owner_id,
        &shock_parent.analysis_id,
        request_id,
        &req_fp,
    )
    .await?
    {
        return Ok(CompleteMatrixCellOutcome {
            diff: existing.assumption_diff.clone(),
            child: Box::new(existing),
            idempotent_hit: true,
        });
    }

    // Deduplicate against any already-existing run in the same thread matching BOTH
    // `portfolio_source`'s holdings and `shock_parent`'s shocks on the same date basis!
    if let Ok(Some(th)) = state
        .store
        .get_analysis_thread(owner_id, &shock_parent.analysis_id)
        .await
    {
        let existing_runs = load_thread_runs(state, owner_id, &th.run_ids).await;
        for r in existing_runs {
            if holdings_economically_equal(&r.holdings_weights, &portfolio_source.holdings_weights)
                && shocks_economically_equal(&r.factor_shocks, &shock_parent.factor_shocks)
                && r.effective_pricing_date == shock_parent.effective_pricing_date
                && r.effective_factor_date == shock_parent.effective_factor_date
            {
                return Ok(CompleteMatrixCellOutcome {
                    diff: r.assumption_diff.clone(),
                    child: Box::new(r),
                    idempotent_hit: true,
                });
            }
        }
    }

    let pf = Portfolio::new(
        &shock_parent.run_id,
        &portfolio_source.scope_label,
        portfolio_source.holdings_weights.clone(),
        shock_parent
            .benchmark_ticker
            .clone()
            .or_else(|| portfolio_source.benchmark_ticker.clone()),
    )
    .map_err(map_free_engine_error)?;

    let pinned_date = shock_parent
        .requested_as_of_date
        .as_deref()
        .or(shock_parent.effective_pricing_date.as_deref())
        .or(shock_parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = Box::pin(evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &shock_parent.factor_shocks,
        None,
        false,
        4.0,
        pinned_date,
    ))
    .await
    .map_err(map_free_engine_error)?;

    let mut diff = Vec::new();
    let mut all_tks: Vec<String> = shock_parent
        .holdings_weights
        .keys()
        .chain(portfolio_source.holdings_weights.keys())
        .cloned()
        .collect();
    all_tks.sort();
    all_tks.dedup();
    for tk in all_tks {
        let w_before = shock_parent
            .holdings_weights
            .get(&tk)
            .copied()
            .unwrap_or(0.0);
        let w_after = portfolio_source
            .holdings_weights
            .get(&tk)
            .copied()
            .unwrap_or(0.0);
        if (w_after - w_before).abs() > 1e-6 {
            diff.push(AssumptionDiffRow {
                key: tk.clone(),
                label: format!("{tk} weight (hypothetical)"),
                unit: "weight".to_string(),
                before: Some(w_before),
                after: Some(w_after),
                delta: Some(w_after - w_before),
                before_display: format!("{:.2}%", w_before * 100.0),
                after_display: format!("{:.2}%", w_after * 100.0),
                locked: false,
                source: "complete_matrix_cell".to_string(),
            });
        }
    }

    let run_id = make_opaque_id(
        "anrun",
        &format!("{}:cell:{}", shock_parent.run_id, portfolio_source.run_id),
    );
    let mut next_payload = shock_parent.payload.clone();
    if let Some(obj) = next_payload.as_object_mut() {
        obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
        obj.insert(
            "ticker_betas_rel".to_string(),
            json!(outcome.ticker_betas_rel),
        );
    }
    let lbl = branch_label.unwrap_or_else(|| {
        format!(
            "{} · {}",
            portfolio_source.branch_label, shock_parent.branch_label
        )
    });

    let mut child = AnalysisRunRecord {
        run_id,
        analysis_id: shock_parent.analysis_id.clone(),
        parent_run_id: Some(shock_parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label: lbl,
        operation_kind: AnalysisOperationKind::Branch,
        analysis_kind: AnalysisKind::WhatIf,
        scope_label: portfolio_source.scope_label.clone(),
        selector: portfolio_source.selector.clone(),
        resolved_positions: portfolio_source.resolved_positions.clone(),
        holdings_weights: portfolio_source.holdings_weights.clone(),
        holdings_basis: portfolio_source.holdings_basis.clone(),
        nav_reporting: portfolio_source
            .nav_reporting
            .or(shock_parent.nav_reporting),
        reporting_currency: shock_parent.reporting_currency.clone(),
        fx_rates_to_reporting: shock_parent.fx_rates_to_reporting.clone(),
        fx_snapshot: shock_parent.fx_snapshot.clone(),
        request_id: request_id.map(str::to_string),
        request_fingerprint: request_id.map(|_| req_fp.clone()),
        data_complete: shock_parent.data_complete,
        excluded_balance_count: shock_parent.excluded_balance_count,
        requested_as_of_date: shock_parent.requested_as_of_date.clone(),
        effective_pricing_date: shock_parent.effective_pricing_date.clone(),
        effective_fx_date: shock_parent.effective_fx_date.clone(),
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: shock_parent.completion_enabled,
        horizon_label: shock_parent.horizon_label.clone(),
        benchmark_ticker: shock_parent.benchmark_ticker.clone(),
        factor_shocks: shock_parent.factor_shocks.clone(),
        factor_units: shock_parent.factor_units.clone(),
        locked_factors: shock_parent.locked_factors.clone(),
        assumptions_summary: vec![
            format!(
                "Completed matched case: holdings from {} + shocks/locks from {}",
                portfolio_source.run_id, shock_parent.run_id
            ),
            if shock_parent.locked_factors.is_empty() {
                "Locks: none".to_string()
            } else {
                format!(
                    "Preserved locks: {}",
                    shock_parent.locked_factors.join(", ")
                )
            },
        ],
        assumption_diff: diff.clone(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: compute_input_pin_hash(
            &portfolio_source.holdings_weights,
            &shock_parent.factor_shocks,
            shock_parent.effective_pricing_date.as_deref(),
            shock_parent.effective_factor_date.as_deref(),
            &shock_parent.reporting_currency,
            AnalysisKind::WhatIf,
        ),
        run_manifest: shock_parent.run_manifest.clone(),
        coverage: portfolio_source
            .coverage
            .clone()
            .or_else(|| shock_parent.coverage.clone()),
        warnings: shock_parent.warnings.clone(),
        payload: next_payload,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };
    let wf = build_chart_spec_for_run(
        &child,
        AnalysisChartType::PnlWaterfall,
        Some(&child.reporting_currency),
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    child.default_chart_id = Some(wf.chart_id.clone());
    child.charts = vec![wf];
    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok(CompleteMatrixCellOutcome {
        child: Box::new(child),
        diff,
        idempotent_hit: false,
    })
}

/// Input for executing a previewed position size across matched markets ($0 engine runs).
#[derive(Debug, Clone, Default)]
pub struct MultiMarketSizeTestInput {
    pub comparison_id: Option<String>,
    pub preview_id: Option<String>,
    pub preview_digest: Option<String>,
    pub expected_settings_version: Option<u64>,
    pub parent_run_ids: Vec<String>,
    pub proposed_weights: IndexMap<String, f64>,
    pub size_label: String,
    pub request_id: Option<String>,
    pub reporting_currency: Option<String>,
    pub lang: String,
}

/// Outcome of executing a candidate position size across all matched markets ($0 engine runs).
/// Keeps the original saved comparison intact and reports honest verification status, partial failures,
/// and predicted-vs-actual reconciliation.
#[derive(Debug, Clone, Serialize)]
pub struct MultiMarketSizeTestOutcome {
    pub original_comparison_id: Option<String>,
    pub preview_id: Option<String>,
    pub preview_digest: Option<String>,
    pub new_comparison: Option<Box<AnalysisComparisonResponse>>,
    pub created_runs: Vec<AnalysisRunRecord>,
    pub predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow>,
    pub verification_status: String,
    pub verification_summary: String,
    pub idempotent_hits: usize,
    pub partial_failures: Vec<String>,
    pub summary_markdown: String,
    pub actual_cost_usd: f64,
}

/// Register an immutable server-resolved sizing preview in `AnalysisReviewCache`, bound to
/// `(owner_id, comparison_id, settings_version, client_tab_id, run_ids, input_pin_hashes)`.
pub(crate) fn register_sizing_preview_from_comparison(
    state: &AppState,
    owner_id: &str,
    cmp: &mut AnalysisComparisonResponse,
    cmp_runs: &[AnalysisRunRecord],
    sizing_req: &PositionSizingRequest,
    settings_version: u64,
    client_tab_id: Option<&str>,
) -> Option<SizingPreviewRecord> {
    let cid = cmp.comparison_id.clone()?;
    let ps = cmp.position_sizing.as_deref_mut()?;
    let active_pt = ps
        .selected_preview
        .as_ref()
        .or(ps.recommended_point.as_ref())?
        .clone();
    let preview_id = active_pt.preview_id.clone()?;
    let preview_digest = active_pt.preview_digest.clone()?;

    let run_map: IndexMap<&str, &AnalysisRunRecord> =
        cmp_runs.iter().map(|r| (r.run_id.as_str(), r)).collect();
    let parent_run_ids: Vec<String> = if let Some(ref offer) = ps.multi_market_test_offer {
        offer
            .child_market_plans
            .iter()
            .map(|p| p.parent_run_id.clone())
            .collect()
    } else if let Some(ref m) = cmp.matrix {
        m.cells
            .iter()
            .filter(|c| c.row_idx == 0 && c.status == "present")
            .filter_map(|c| c.run_id.clone())
            .collect()
    } else {
        Vec::new()
    };

    let mut input_pin_hashes = IndexMap::new();
    let mut locked_factors_by_parent = IndexMap::new();
    let mut effective_dates_by_parent = IndexMap::new();
    for pid in &parent_run_ids {
        if let Some(r) = run_map.get(pid.as_str()).copied() {
            input_pin_hashes.insert(pid.clone(), r.input_pin_hash.clone());
            locked_factors_by_parent.insert(pid.clone(), r.locked_factors.clone());
            effective_dates_by_parent.insert(
                pid.clone(),
                r.effective_pricing_date
                    .clone()
                    .or_else(|| r.requested_as_of_date.clone()),
            );
        }
    }

    let now = Utc::now();
    let expires_at = now + ChronoDuration::hours(2);
    if let Some(ref mut offer) = ps.multi_market_test_offer {
        offer.settings_version = Some(settings_version.max(1));
        offer.expires_at = Some(expires_at);
    }

    let proposed_weights = ps
        .multi_market_test_offer
        .as_ref()
        .map(|o| o.proposed_weights.clone())
        .unwrap_or_default();
    let predicted_effects_by_parent = ps
        .multi_market_test_offer
        .as_ref()
        .map(|o| o.predicted_effects_by_parent.clone())
        .unwrap_or_default();

    let mut stored_req = sizing_req.clone();
    stored_req.preview_size = Some(active_pt.size_value);
    stored_req.size_unit = active_pt.size_unit.clone();
    stored_req.increment = Some(ps.increment);
    stored_req.direction = Some(ps.direction.clone());
    stored_req.preview_id = Some(preview_id.clone());
    stored_req.client_tab_id = client_tab_id.map(str::to_string);
    if stored_req.size_unit == "cash" && stored_req.size_currency.is_none() {
        stored_req.size_currency = Some(ps.currency.clone());
    }

    let account_plan_digest = ps
        .multi_market_test_offer
        .as_ref()
        .and_then(|o| o.account_plan_digest.clone())
        .or_else(|| {
            Some(compute_account_plan_digest(
                &ps.ticker,
                &ps.proceeds_ticker,
                &ps.direction,
                active_pt.exact_holding_fraction,
                &ps.currency,
                &active_pt.account_legs,
                active_pt.fee_summary.as_ref(),
                !active_pt.account_legs.is_empty() && active_pt.confirmable,
            ))
        });
    let fx_rates_to_preview_ccy = parent_run_ids
        .first()
        .and_then(|pid| run_map.get(pid.as_str()).copied())
        .map(|r| r.fx_rates_to_reporting.clone())
        .unwrap_or_default();

    let rec = SizingPreviewRecord {
        preview_id,
        preview_digest,
        owner_id: owner_id.to_string(),
        analysis_id: cmp.analysis_id.clone(),
        comparison_id: cid,
        settings_version: settings_version.max(1),
        client_tab_id: client_tab_id.map(str::to_string),
        run_ids: cmp.ordered_run_ids.clone(),
        parent_run_ids,
        input_pin_hashes,
        locked_factors_by_parent,
        effective_dates_by_parent,
        ticker: ps.ticker.clone(),
        proceeds_ticker: ps.proceeds_ticker.clone(),
        direction: ps.direction.clone(),
        size_value: active_pt.size_value,
        size_unit: active_pt.size_unit.clone(),
        size_display: active_pt.size_display.clone(),
        exact_holding_fraction: active_pt.exact_holding_fraction,
        proposed_weights,
        account_legs: active_pt.account_legs.clone(),
        fee_summary: active_pt.fee_summary.clone(),
        predicted_effects_by_parent,
        confirmable: active_pt.confirmable && ps.multi_market_test_offer.is_some(),
        blocked_reason: active_pt.blocked_reason.clone(),
        sizing_request: stored_req,
        multi_market_offer: ps.multi_market_test_offer.clone(),
        created_at: now,
        expires_at,
        currency: Some(ps.currency.clone()),
        account_plan_digest,
        fx_rates_to_preview_ccy,
    };
    state.analysis_review_cache.put_sizing_preview(rec.clone());
    Some(rec)
}

/// Derive updated hypothetical `resolved_positions`, rebuilt `valuation_positions`, and
/// post-fee balance sheet for an immutable child run without mutating the parent snapshot.
/// Explicitly strips/invalidates stale parent analytics so inherited parent risk/factor payloads
/// can never misdescribe the hypothetical child.
fn build_hypothetical_child_positions_and_payload(
    parent: &AnalysisRunRecord,
    norm_weights: &IndexMap<String, f64>,
    bound_preview: Option<&SizingPreviewRecord>,
    pnl_val: Value,
    betas_val: Value,
) -> (Vec<PositionRecord>, Value, SizingExecutionProvenance) {
    let mut updated_positions = parent.resolved_positions.clone();
    let mut next_payload = parent.payload.clone();

    // Strip stale inherited analytics that described the PARENT holdings!
    if let Some(obj) = next_payload.as_object_mut() {
        for stale_key in [
            "risk_analytics",
            "factor_loadings",
            "monte_carlo",
            "decomposition",
            "historical_analogs",
            "narrative_decomposition",
            "optimization",
            "predictive_stress",
        ] {
            obj.remove(stale_key);
        }
        obj.insert("portfolio_pnl".to_string(), pnl_val);
        obj.insert("ticker_betas_rel".to_string(), betas_val);
        obj.insert("inherited_analytics_invalidated".to_string(), json!(true));
        obj.insert(
            "inherited_analytics_note".to_string(),
            json!("Inherited parent risk/factor analytics were cleared because hypothetical holdings changed; rerun analytics on this child if needed."),
        );
    }

    let (provenance, updated_cash_note) = if let Some(rec) = bound_preview {
        let preview_ccy = rec
            .currency
            .as_deref()
            .or_else(|| rec.fee_summary.as_ref().map(|f| f.currency.as_str()))
            .unwrap_or(parent.reporting_currency.as_str());

        // Apply per-account leg deltas onto `updated_positions`, preserving account & instrument identity
        // and locked/step/fee notes!
        if !rec.account_legs.is_empty() {
            let mut matched_leg_indices: Vec<bool> = vec![false; rec.account_legs.len()];
            for pos in &mut updated_positions {
                if !pos.ticker.eq_ignore_ascii_case(&rec.ticker) {
                    continue;
                }
                let leg_idx = rec.account_legs.iter().enumerate().position(|(i, leg)| {
                    !matched_leg_indices[i]
                        && ((pos.instrument_id.is_some()
                            && leg.instrument_id.is_some()
                            && pos.instrument_id == leg.instrument_id)
                            || pos.account.as_deref().is_some_and(|a| {
                                a.eq_ignore_ascii_case(&leg.account_id)
                                    || a.eq_ignore_ascii_case(&leg.account_label)
                            }))
                });
                if let Some(li) = leg_idx {
                    matched_leg_indices[li] = true;
                    let leg = &rec.account_legs[li];
                    pos.quantity = leg.ending_shares.max(0.0);
                    pos.updated_at = Utc::now();
                }
            }
            // If parent had no `resolved_positions` (e.g., explicit `account_constraints` on weight fixture),
            // synthesize hypothetical child `PositionRecord`s from the validated account legs!
            let any_tk_pos = updated_positions
                .iter()
                .any(|p| p.ticker.eq_ignore_ascii_case(&rec.ticker));
            if !any_tk_pos {
                for leg in &rec.account_legs {
                    let unit_px_preview = if leg.delta_shares.abs() > 1e-9 {
                        Some(leg.gross_value_reporting / leg.delta_shares.abs())
                    } else {
                        rec.fee_summary.as_ref().and_then(|fs| {
                            let tot_d: f64 =
                                rec.account_legs.iter().map(|l| l.delta_shares.abs()).sum();
                            (tot_d > 1e-9).then_some(fs.gross_transfer_reporting / tot_d)
                        })
                    };
                    let unit_px_parent = unit_px_preview.and_then(|px| {
                        convert_amount_via_run_fx(
                            parent,
                            px,
                            preview_ccy,
                            &parent.reporting_currency,
                        )
                    });
                    let mut note_parts = vec![
                        format!("locked_shares={}", leg.locked_shares),
                        format!("step_shares={}", leg.step_shares),
                    ];
                    if let Some(ac) = rec
                        .sizing_request
                        .account_constraints
                        .iter()
                        .find(|c| c.account_id == leg.account_id)
                    {
                        if let Some(ff) = ac.fee_fixed_reporting {
                            note_parts.push(format!("fee_fixed={ff}"));
                        }
                        if let Some(fb) = ac.fee_bps {
                            note_parts.push(format!("fee_bps={fb}"));
                        }
                    }
                    updated_positions.push(PositionRecord {
                        position_id: format!("hyp_{}_{}", rec.ticker, leg.account_id),
                        instrument_id: leg.instrument_id.clone(),
                        instrument_name: format!("{} ({})", rec.ticker, leg.account_label),
                        ticker: rec.ticker.clone(),
                        isin: None,
                        exchange: None,
                        asset_class: AssetClass::UsEquity,
                        input_mode: PositionInputMode::Shares,
                        quantity: leg.ending_shares.max(0.0),
                        unit_multiplier: 1.0,
                        quotation_convention: None,
                        currency: parent.reporting_currency.clone(),
                        avg_acquisition_price: None,
                        original_investment_amount: None,
                        acquisition_date: None,
                        manual_price: unit_px_parent,
                        manual_market_value: None,
                        manual_valuation_date: parent
                            .effective_pricing_date
                            .as_deref()
                            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
                        account: Some(leg.account_label.clone()),
                        brokerage: Some(leg.account_id.clone()),
                        owner_label: Some("Hypothetical".to_string()),
                        tax_wrapper: leg.tax_wrapper.clone(),
                        liquidity_tier: None,
                        tags: vec!["hypothetical".to_string()],
                        notes: note_parts.join(" "),
                        data_source: Some("hypothetical_sizing".to_string()),
                        valuation_method: ValuationMethod::default(),
                        risk_proxy: None,
                        tax_lots: Vec::new(),
                        is_liability: false,
                        source_portfolio_id: None,
                        source_portfolio_ids: Vec::new(),
                        source_position_ids: Vec::new(),
                        lineage_key: None,
                        updated_at: Utc::now(),
                    });
                }
            }
        }

        // Update / insert net cash proceeds position after fees!
        let mut cash_delta_parent_ccy = 0.0_f64;
        if let Some(ref fs) = rec.fee_summary {
            cash_delta_parent_ccy = convert_amount_via_run_fx(
                parent,
                fs.net_cash_delta_reporting,
                &fs.currency,
                &parent.reporting_currency,
            )
            .unwrap_or(fs.net_cash_delta_reporting);
        } else if let Some(nav_parent) = parent.nav_reporting {
            let old_cash_w = parent
                .holdings_weights
                .get(&rec.proceeds_ticker)
                .copied()
                .unwrap_or(0.0);
            let new_cash_w = norm_weights
                .get(&rec.proceeds_ticker)
                .copied()
                .unwrap_or(0.0);
            cash_delta_parent_ccy = (new_cash_w - old_cash_w) * nav_parent;
        }
        if cash_delta_parent_ccy.abs() > 1e-6 {
            if let Some(cpos) = updated_positions
                .iter_mut()
                .find(|p| p.ticker.eq_ignore_ascii_case(&rec.proceeds_ticker))
            {
                let delta_in_pos_ccy = convert_amount_via_run_fx(
                    parent,
                    cash_delta_parent_ccy,
                    &parent.reporting_currency,
                    &cpos.currency,
                )
                .unwrap_or(cash_delta_parent_ccy);
                cpos.quantity = (cpos.quantity + delta_in_pos_ccy).max(0.0);
                cpos.updated_at = Utc::now();
            } else {
                updated_positions.push(PositionRecord {
                    position_id: format!("hyp_cash_{}", rec.proceeds_ticker),
                    instrument_id: Some(format!("cash_{}", rec.proceeds_ticker)),
                    instrument_name: format!(
                        "Hypothetical {} Proceeds (net of fees)",
                        rec.proceeds_ticker
                    ),
                    ticker: rec.proceeds_ticker.clone(),
                    isin: None,
                    exchange: None,
                    asset_class: AssetClass::Cash,
                    input_mode: PositionInputMode::MonetaryBalance,
                    quantity: cash_delta_parent_ccy.max(0.0),
                    unit_multiplier: 1.0,
                    quotation_convention: None,
                    currency: parent.reporting_currency.clone(),
                    avg_acquisition_price: Some(1.0),
                    original_investment_amount: None,
                    acquisition_date: None,
                    manual_price: Some(1.0),
                    manual_market_value: Some(cash_delta_parent_ccy.max(0.0)),
                    manual_valuation_date: parent
                        .effective_pricing_date
                        .as_deref()
                        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
                    account: Some("Hypothetical Proceeds".to_string()),
                    brokerage: None,
                    owner_label: Some("Hypothetical".to_string()),
                    tax_wrapper: None,
                    liquidity_tier: None,
                    tags: vec!["hypothetical".to_string(), "cash".to_string()],
                    notes: "net_of_explicit_fees".to_string(),
                    data_source: Some("hypothetical_sizing".to_string()),
                    valuation_method: ValuationMethod::default(),
                    risk_proxy: None,
                    tax_lots: Vec::new(),
                    is_liability: false,
                    source_portfolio_id: None,
                    source_portfolio_ids: Vec::new(),
                    source_position_ids: Vec::new(),
                    lineage_key: None,
                    updated_at: Utc::now(),
                });
            }
        }

        // Rebuild `payload["valuation_positions"]` cleanly if parent carried valuation_positions
        // or updated positions exist, so reloading the child sees accurate post-trade quantities/values!
        if let Some(obj) = next_payload.as_object_mut() {
            if let Some(arr) = obj
                .get("valuation_positions")
                .and_then(|v| v.as_array())
                .cloned()
            {
                let mut rebuilt = Vec::new();
                for mut vp in arr {
                    let pid = vp.get("position_id").and_then(|v| v.as_str()).unwrap_or("");
                    let tk = vp.get("ticker").and_then(|v| v.as_str()).unwrap_or("");
                    let acct = vp.get("account").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(upos) = updated_positions.iter().find(|p| {
                        (!pid.is_empty() && p.position_id == pid)
                            || (p.ticker.eq_ignore_ascii_case(tk)
                                && p.account
                                    .as_deref()
                                    .is_some_and(|a| a.eq_ignore_ascii_case(acct)))
                    }) {
                        let px_local = vp
                            .get("current_price_local")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        let mult = vp
                            .get("unit_multiplier")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(1.0);
                        let fx = vp
                            .get("fx_rate_to_reporting")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(1.0);
                        if let Some(vo) = vp.as_object_mut() {
                            vo.insert("quantity".to_string(), json!(upos.quantity));
                            if px_local > 0.0 {
                                vo.insert(
                                    "reporting_market_value".to_string(),
                                    json!(upos.quantity * mult * px_local * fx),
                                );
                            }
                        }
                    }
                    rebuilt.push(vp);
                }
                if cash_delta_parent_ccy.abs() > 1e-6 {
                    rebuilt.push(json!({
                        "position_id": format!("hyp_cash_{}", rec.proceeds_ticker),
                        "ticker": rec.proceeds_ticker,
                        "quantity": cash_delta_parent_ccy.max(0.0),
                        "unit_multiplier": 1.0,
                        "original_currency": parent.reporting_currency,
                        "current_price_local": 1.0,
                        "fx_rate_to_reporting": 1.0,
                        "reporting_market_value": cash_delta_parent_ccy.max(0.0),
                        "account": "Hypothetical Proceeds"
                    }));
                }
                obj.insert("valuation_positions".to_string(), Value::Array(rebuilt));
            }
            if let Some(ref fs) = rec.fee_summary {
                obj.insert(
                    "balance_sheet_after".to_string(),
                    json!({
                        "currency": fs.currency,
                        "opening_nav_reporting": fs.opening_nav_reporting,
                        "explicit_fee_reporting": fs.total_fee_reporting,
                        "gross_transfer_reporting": fs.gross_transfer_reporting,
                        "net_cash_delta_reporting": fs.net_cash_delta_reporting,
                        "post_fee_nav_reporting": fs.post_fee_nav_reporting,
                        "scenario_exposure_basis": "common_initial_wealth",
                    }),
                );
            }
        }

        let verified_acct = !rec.account_legs.is_empty()
            && rec.confirmable
            && rec
                .fee_summary
                .as_ref()
                .map(|f| f.fee_schedule_complete && !f.gross_only_preview)
                .unwrap_or(true);
        let acct_plan_digest = rec.account_plan_digest.clone().unwrap_or_else(|| {
            compute_account_plan_digest(
                &rec.ticker,
                &rec.proceeds_ticker,
                &rec.direction,
                rec.exact_holding_fraction,
                preview_ccy,
                &rec.account_legs,
                rec.fee_summary.as_ref(),
                verified_acct,
            )
        });
        let prov = SizingExecutionProvenance {
            preview_id: Some(rec.preview_id.clone()),
            preview_digest: Some(rec.preview_digest.clone()),
            account_plan_digest: Some(acct_plan_digest),
            settings_version: rec.settings_version,
            size_unit: rec.size_unit.clone(),
            size_value: rec.size_value,
            direction: rec.direction.clone(),
            ticker: rec.ticker.clone(),
            proceeds_ticker: rec.proceeds_ticker.clone(),
            exact_holding_fraction: rec.exact_holding_fraction,
            account_legs: rec.account_legs.clone(),
            fee_summary: rec.fee_summary.clone(),
            currency: preview_ccy.to_string(),
            verified_account_level: verified_acct,
            inherited_analytics_invalidated: true,
            predicted_delta_reporting: rec.predicted_effects_by_parent.get(&parent.run_id).copied(),
            actual_gross_delta_reporting: None,
            actual_net_delta_reporting: None,
        };
        (prov, true)
    } else {
        // Legacy weights-only execution: NEVER inherits verified account-level status!
        if let Some(obj) = next_payload.as_object_mut() {
            obj.remove("valuation_positions");
        }
        updated_positions.clear();
        let prov = SizingExecutionProvenance {
            preview_id: None,
            preview_digest: None,
            account_plan_digest: Some("legacy_weights_only".to_string()),
            settings_version: 0,
            size_unit: "weights".to_string(),
            size_value: 0.0,
            direction: "trim".to_string(),
            ticker: String::new(),
            proceeds_ticker: String::new(),
            exact_holding_fraction: None,
            account_legs: Vec::new(),
            fee_summary: None,
            currency: parent.reporting_currency.clone(),
            verified_account_level: false,
            inherited_analytics_invalidated: true,
            predicted_delta_reporting: None,
            actual_gross_delta_reporting: None,
            actual_net_delta_reporting: None,
        };
        (prov, false)
    };
    let _ = updated_cash_note;
    if let Ok(val) = serde_json::to_value(&provenance) {
        if let Some(obj) = next_payload.as_object_mut() {
            obj.insert("sizing_provenance".to_string(), val);
        }
    }
    (updated_positions, next_payload, provenance)
}

pub async fn execute_multi_market_size_test(
    state: &AppState,
    owner_id: &str,
    input: MultiMarketSizeTestInput,
) -> std::result::Result<MultiMarketSizeTestOutcome, ApiError> {
    let lang = if input.lang.trim().is_empty() {
        "en"
    } else {
        input.lang.as_str()
    };

    // 1. Validate immutable server preview binding when `preview_id` is supplied (NEVER mutate on failure!)
    //    Recovers cleanly from durable persisted comparison views across process restarts while
    //    still enforcing owner, expiry, settings_version, preview_digest, account_plan_digest & parent IDs!
    let bound_preview: Option<SizingPreviewRecord> = if let Some(ref pid) = input.preview_id {
        let rec = lookup_sizing_preview_durable(
            state,
            owner_id,
            pid,
            input.comparison_id.as_deref(),
        )
        .await
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Preview '{pid}' was not found for this owner or has been evicted. Request a fresh preview before confirming (0 runs created)."
            ))
        })?;
        if rec.expires_at <= Utc::now() {
            return Err(ApiError::conflict(format!(
                "Preview '{pid}' expired at {}. Re-preview before confirming (0 runs created).",
                rec.expires_at.to_rfc3339()
            )));
        }
        if !rec.confirmable {
            return Err(ApiError::unprocessable(format!(
                "Preview '{pid}' ({}) is not confirmable: {} (0 runs created).",
                rec.size_display,
                rec.blocked_reason
                    .as_deref()
                    .unwrap_or("violates financial, step-grid, or account constraints")
            )));
        }
        if let Some(ref exp_dig) = input.preview_digest {
            if exp_dig != &rec.preview_digest {
                return Err(ApiError::conflict(format!(
                    "Preview digest mismatch for '{pid}': confirmation payload does not match the server-validated preview (0 runs created)."
                )));
            }
        }
        if let Some(ref cid) = input.comparison_id {
            if cid != &rec.comparison_id {
                return Err(ApiError::conflict(format!(
                    "Preview '{pid}' belongs to comparison '{}', not '{cid}' (0 runs created).",
                    rec.comparison_id
                )));
            }
        }
        if !input.proposed_weights.is_empty()
            && !holdings_economically_equal(&input.proposed_weights, &rec.proposed_weights)
        {
            return Err(ApiError::conflict(format!(
                "Confirmation weights do not match immutable server preview '{pid}' ({}) — refusing to execute altered weights (0 runs created).",
                rec.size_display
            )));
        }
        if !input.parent_run_ids.is_empty() && input.parent_run_ids != rec.parent_run_ids {
            return Err(ApiError::conflict(format!(
                "Confirmation parent_run_ids do not match immutable server preview '{pid}' (0 runs created)."
            )));
        }
        Some(rec)
    } else {
        None
    };

    let effective_comparison_id = input
        .comparison_id
        .clone()
        .or_else(|| bound_preview.as_ref().map(|p| p.comparison_id.clone()));
    let effective_proposed_weights = if let Some(ref rec) = bound_preview {
        rec.proposed_weights.clone()
    } else {
        input.proposed_weights.clone()
    };
    let effective_parent_ids = if !input.parent_run_ids.is_empty() {
        input.parent_run_ids.clone()
    } else if let Some(ref rec) = bound_preview {
        rec.parent_run_ids.clone()
    } else {
        Vec::new()
    };
    let size_label = if !input.size_label.trim().is_empty() {
        input.size_label.clone()
    } else if let Some(ref rec) = bound_preview {
        format!(
            "{} {} {}",
            if rec.direction == "add" {
                "Add"
            } else {
                "Trim"
            },
            rec.ticker,
            rec.size_display
        )
    } else {
        "Candidate size".to_string()
    };

    if effective_proposed_weights.is_empty() {
        return Err(ApiError::bad_request(
            "test_size_across_markets requires a valid server preview_id or non-empty proposed_weights.",
        ));
    }

    let mut active_rules: Vec<ComparisonThresholdRule> = Vec::new();
    let mut ref_run_id_opt: Option<String> = None;
    let mut eff_ccy = input.reporting_currency.clone();
    let mut base_parents: Vec<AnalysisRunRecord> = Vec::new();

    // STRICT PARENT CHECK: NEVER silently skip an unresolved explicit parent_run_id or infer row 0!
    if !effective_parent_ids.is_empty() {
        for pid in &effective_parent_ids {
            let r = get_cached_analysis_run(state, owner_id, pid)
                .await?
                .ok_or_else(|| {
                    ApiError::not_found(format!(
                        "Explicit parent run '{pid}' was not found or is inaccessible; refusing to drop or substitute another market (0 runs created)."
                    ))
                })?;
            if let Some(ref rec) = bound_preview {
                if let Some(exp_hash) = rec.input_pin_hashes.get(pid) {
                    if &r.input_pin_hash != exp_hash {
                        return Err(ApiError::conflict(format!(
                            "Parent run '{pid}' input hash changed since preview '{}'; re-preview before confirming (0 runs created).",
                            rec.preview_id
                        )));
                    }
                }
            }
            if !base_parents.iter().any(|x| x.run_id == r.run_id) {
                base_parents.push(r);
            }
        }
    }

    if let Some(ref cid) = effective_comparison_id {
        let orig_cmp = Box::pin(resolve_comparison_view(
            state,
            owner_id,
            ResolveComparisonInput {
                comparison_id: Some(cid.clone()),
                reporting_currency: eff_ccy.clone(),
                language: Some(lang.to_string()),
                persist: false,
                ..Default::default()
            },
        ))
        .await?;
        if let Some(ref pv) = orig_cmp.persisted_view {
            let cur_ver = pv.settings_version.max(1);
            if let Some(exp) = input.expected_settings_version {
                if exp != cur_ver {
                    return Err(ApiError::conflict(format!(
                        "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_ver}. Re-preview before confirming (0 runs created)."
                    )));
                }
            }
            if let Some(ref rec) = bound_preview {
                if rec.settings_version != cur_ver {
                    return Err(ApiError::conflict(format!(
                        "Preview '{}' was built on comparison settings v{}, but comparison '{cid}' is now at v{cur_ver}. Re-preview before confirming (0 runs created).",
                        rec.preview_id, rec.settings_version
                    )));
                }
                if !rec.run_ids.is_empty() && pv.run_ids != rec.run_ids {
                    return Err(ApiError::conflict(format!(
                        "Comparison '{cid}' membership changed since preview '{}'. Re-preview before confirming (0 runs created).",
                        rec.preview_id
                    )));
                }
            }
            active_rules = pv.threshold_rules.clone();
            ref_run_id_opt = pv.reference_run_id.clone();
            if eff_ccy.is_none() {
                eff_ccy = Some(pv.reporting_currency.clone());
            }
        }
        if base_parents.is_empty() {
            if let Some(ref m) = orig_cmp.matrix {
                for ci in 0..m.cols.len() {
                    let cell = m
                        .cells
                        .iter()
                        .find(|c| c.row_idx == 0 && c.col_idx == ci && c.status == "present");
                    let Some(rid) = cell.and_then(|c| c.run_id.as_deref()) else {
                        return Err(ApiError::conflict(format!(
                            "Market '{}' is missing a reference parent run; refusing to run an incomplete multi-market test (0 runs created).",
                            m.cols[ci].label
                        )));
                    };
                    let r = get_cached_analysis_run(state, owner_id, rid)
                        .await?
                        .ok_or_else(|| {
                            ApiError::not_found(format!(
                                "Reference parent run '{rid}' under '{}' could not be loaded (0 runs created).",
                                m.cols[ci].label
                            ))
                        })?;
                    if !base_parents.iter().any(|x| x.run_id == r.run_id) {
                        base_parents.push(r);
                    }
                }
            }
        }
    }
    if base_parents.is_empty() {
        return Err(ApiError::not_found(
            "No parent market runs found to test the proposed position size.",
        ));
    }

    let analysis_id = base_parents[0].analysis_id.clone();
    let existing_runs = state
        .store
        .list_analysis_runs(owner_id, Some(&analysis_id))
        .await
        .map_err(map_store_error)?;

    let mut created_runs: Vec<AnalysisRunRecord> = Vec::new();
    let mut predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow> = Vec::new();
    let mut idempotent_hits = 0usize;
    let mut partial_failures: Vec<String> = Vec::new();

    let preview_ccy_ref = bound_preview
        .as_ref()
        .and_then(|p| {
            p.currency
                .as_deref()
                .or_else(|| p.fee_summary.as_ref().map(|f| f.currency.as_str()))
        })
        .unwrap_or(base_parents[0].reporting_currency.as_str());
    let total_fee_in_preview_ccy = bound_preview
        .as_ref()
        .and_then(|p| p.fee_summary.as_ref())
        .map(|f| f.total_fee_reporting)
        .unwrap_or(0.0);
    let fee_ccy_ref = bound_preview
        .as_ref()
        .and_then(|p| p.fee_summary.as_ref())
        .map(|f| f.currency.as_str())
        .unwrap_or(preview_ccy_ref);
    let effective_account_plan_digest = bound_preview
        .as_ref()
        .and_then(|p| p.account_plan_digest.clone())
        .unwrap_or_else(|| "legacy_weights_only".to_string());
    let effective_verified_account_level = bound_preview
        .as_ref()
        .map(|p| {
            !p.account_legs.is_empty()
                && p.confirmable
                && p.fee_summary
                    .as_ref()
                    .map(|f| f.fee_schedule_complete && !f.gross_only_preview)
                    .unwrap_or(true)
        })
        .unwrap_or(false);
    let plan_fp_tag = format!(
        "plan:{}|pv:{}|dig:{}|ver:{}",
        effective_account_plan_digest,
        bound_preview
            .as_ref()
            .map(|p| p.preview_id.as_str())
            .unwrap_or("legacy"),
        bound_preview
            .as_ref()
            .map(|p| p.preview_digest.as_str())
            .unwrap_or("legacy"),
        bound_preview
            .as_ref()
            .map(|p| p.settings_version)
            .unwrap_or(0)
    );

    for parent in &base_parents {
        let sub_req_id = input
            .request_id
            .as_deref()
            .map(|r| format!("{r}:{}", parent.run_id));
        let mut fp_locks = parent.locked_factors.clone();
        fp_locks.push(plan_fp_tag.clone());
        let req_fp = compute_request_fingerprint(
            "test_size_across_markets",
            &parent.run_id,
            None,
            &parent.factor_shocks,
            &effective_proposed_weights,
            &fp_locks,
            parent.completion_enabled.unwrap_or(false),
            None,
            &[],
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
        );

        let child_opt: Option<AnalysisRunRecord> = if let Some(ref srid) = sub_req_id {
            if let Some(existing) = existing_runs
                .iter()
                .find(|r| r.request_id.as_deref() == Some(srid.as_str()))
            {
                // Strict fingerprint equality: a changed fee schedule, account split, preview_id,
                // or settings_version reusing the same request_id MUST return 409 Conflict!
                if existing.request_fingerprint.as_deref() == Some(req_fp.as_str()) {
                    idempotent_hits += 1;
                    Some(existing.clone())
                } else {
                    return Err(ApiError::conflict(format!(
                        "Request ID '{srid}' was already used for a different plan (weights, fees, account split, or preview) on run '{}'; refusing to reuse or overwrite (0 runs created).",
                        existing.run_id
                    )));
                }
            } else {
                None
            }
        } else {
            None
        };

        let child_opt = child_opt.or_else(|| {
            // Reuse existing child ONLY when parent, weights, shocks, pricing date, AND exact
            // `account_plan_digest` + `verified_account_level` match (so S$1+S$2 never reuses S$1+S$3,
            // distinct equal-fee splits never collide, and legacy weights-only never inherits account-verified status!).
            let found = existing_runs.iter().find(|r| {
                let prov_matches = match r.sizing_provenance() {
                    Some(prov) => {
                        prov.account_plan_digest.as_deref()
                            == Some(effective_account_plan_digest.as_str())
                            && prov.verified_account_level == effective_verified_account_level
                    }
                    None => bound_preview.is_none(),
                };
                prov_matches
                    && r.parent_run_id.as_deref() == Some(parent.run_id.as_str())
                    && holdings_economically_equal(&r.holdings_weights, &effective_proposed_weights)
                    && shocks_economically_equal(&r.factor_shocks, &parent.factor_shocks)
                    && r.effective_pricing_date == parent.effective_pricing_date
            });
            if found.is_some() {
                idempotent_hits += 1;
            }
            found.cloned()
        });

        let child = if let Some(existing) = child_opt {
            existing
        } else {
            let mut norm_weights = IndexMap::new();
            for (k, &v) in &effective_proposed_weights {
                if v.abs() > 1e-8 {
                    norm_weights.insert(k.clone(), v);
                }
            }
            let pf = match Portfolio::new(
                parent.scope_label.clone(),
                format!("Multi-market size test ({size_label})"),
                norm_weights.clone(),
                parent.benchmark_ticker.clone(),
            ) {
                Ok(p) => p,
                Err(e) => {
                    partial_failures
                        .push(format!("{}: invalid weights ({e})", parent.branch_label));
                    continue;
                }
            };
            let pinned_date = parent
                .effective_pricing_date
                .as_deref()
                .or(parent.requested_as_of_date.as_deref())
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            let outcome = match Box::pin(evaluate_shocks_for_portfolio(
                &state.deps,
                &pf,
                &parent.factor_shocks,
                None,
                parent.completion_enabled.unwrap_or(false),
                4.0,
                pinned_date,
            ))
            .await
            {
                Ok(o) => o,
                Err(e) => {
                    partial_failures.push(format!("{}: engine error ({e:?})", parent.branch_label));
                    continue;
                }
            };

            let mut diff = Vec::new();
            let mut all_tks: Vec<String> = parent
                .holdings_weights
                .keys()
                .chain(norm_weights.keys())
                .cloned()
                .collect();
            all_tks.sort();
            all_tks.dedup();
            for tk in all_tks {
                let wb = parent.holdings_weights.get(&tk).copied().unwrap_or(0.0);
                let wa = norm_weights.get(&tk).copied().unwrap_or(0.0);
                if (wa - wb).abs() > 1e-6 {
                    diff.push(AssumptionDiffRow {
                        key: tk.clone(),
                        label: format!("{tk} weight (hypothetical {size_label})"),
                        unit: "weight".to_string(),
                        before: Some(wb),
                        after: Some(wa),
                        delta: Some(wa - wb),
                        before_display: format!("{:.3}%", wb * 100.0),
                        after_display: format!("{:.3}%", wa * 100.0),
                        locked: false,
                        source: "test_size_across_markets".to_string(),
                    });
                }
            }

            let run_id = make_opaque_id(
                "anrun",
                &format!(
                    "{}:size:{size_label}:{}",
                    parent.run_id,
                    &effective_account_plan_digest[..effective_account_plan_digest.len().min(18)]
                ),
            );
            let (child_positions, mut next_payload, mut prov) =
                build_hypothetical_child_positions_and_payload(
                    parent,
                    &norm_weights,
                    bound_preview.as_ref(),
                    json!(outcome.pnl),
                    json!(outcome.ticker_betas_rel),
                );
            // Populate actual gross & net deltas in preview currency on the persisted child's provenance.
            if let (Some(bp), Some(nav_pv)) = (
                run_total_pnl(parent),
                run_nav_in_ccy(parent, preview_ccy_ref),
            ) {
                let cp = outcome.pnl.total_pnl;
                let gross_pv = (cp - bp) * nav_pv;
                let fee_pv = if total_fee_in_preview_ccy > 1e-12 {
                    convert_amount_via_run_fx(
                        parent,
                        total_fee_in_preview_ccy,
                        fee_ccy_ref,
                        preview_ccy_ref,
                    )
                    .unwrap_or(total_fee_in_preview_ccy)
                } else {
                    0.0
                };
                prov.actual_gross_delta_reporting = Some(gross_pv);
                prov.actual_net_delta_reporting = Some(gross_pv - fee_pv);
                if let Some(obj) = next_payload.as_object_mut() {
                    if let Ok(v) = serde_json::to_value(&prov) {
                        obj.insert("sizing_provenance".to_string(), v);
                    }
                }
            }
            let preview_note = bound_preview
                .as_ref()
                .map(|r| format!(" · preview `{}` ({})", r.preview_id, r.size_display))
                .unwrap_or_else(|| " · legacy weights-only (not account-verified)".to_string());
            let mut child = AnalysisRunRecord {
                run_id,
                analysis_id: parent.analysis_id.clone(),
                parent_run_id: Some(parent.run_id.clone()),
                owner_id: owner_id.to_string(),
                branch_label: format!("{size_label} · {}", parent.branch_label),
                operation_kind: AnalysisOperationKind::Branch,
                analysis_kind: AnalysisKind::WhatIf,
                scope_label: parent.scope_label.clone(),
                selector: parent.selector.clone(),
                resolved_positions: child_positions,
                holdings_weights: norm_weights.clone(),
                holdings_basis: if bound_preview.is_some()
                    && !bound_preview
                        .as_ref()
                        .unwrap()
                        .account_legs
                        .is_empty()
                {
                    "hypothetical_actual_quantities".to_string()
                } else {
                    parent.holdings_basis.clone()
                },
                nav_reporting: parent.nav_reporting,
                reporting_currency: parent.reporting_currency.clone(),
                fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
                fx_snapshot: parent.fx_snapshot.clone(),
                request_id: sub_req_id,
                request_fingerprint: input.request_id.as_ref().map(|_| req_fp),
                data_complete: parent.data_complete,
                excluded_balance_count: parent.excluded_balance_count,
                requested_as_of_date: parent.requested_as_of_date.clone(),
                effective_pricing_date: parent.effective_pricing_date.clone(),
                effective_fx_date: parent.effective_fx_date.clone(),
                effective_factor_date: Some(outcome.factor_date.clone()),
                effective_factor_observation_end: Some(outcome.factor_date.clone()),
                completion_enabled: parent.completion_enabled,
                horizon_label: parent.horizon_label.clone(),
                benchmark_ticker: parent.benchmark_ticker.clone(),
                factor_shocks: parent.factor_shocks.clone(),
                factor_units: parent.factor_units.clone(),
                locked_factors: parent.locked_factors.clone(),
                assumptions_summary: vec![format!(
                    "Multi-market size test ({size_label}) from parent {} (locks preserved: [{}]){preview_note}",
                    parent.run_id,
                    parent.locked_factors.join(", ")
                )],
                assumption_diff: diff,
                model_version: NAMI_ENGINE_VERSION.to_string(),
                seed: None,
                sampler_version: None,
                seed_exact: true,
                cache_key: None,
                input_pin_hash: compute_input_pin_hash(
                    &norm_weights,
                    &parent.factor_shocks,
                    parent.effective_pricing_date.as_deref(),
                    Some(&outcome.factor_date),
                    &parent.reporting_currency,
                    AnalysisKind::WhatIf,
                ),
                run_manifest: parent.run_manifest.clone(),
                coverage: parent.coverage.clone(),
                warnings: parent.warnings.clone(),
                payload: next_payload,
                default_chart_id: None,
                charts: Vec::new(),
                reviews: Vec::new(),
                created_at: Utc::now(),
                expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
            };
            let wf = build_chart_spec_for_run(
                &child,
                AnalysisChartType::PnlWaterfall,
                Some(&child.reporting_currency),
                Some(8),
                Some("holding"),
                None,
                lang,
                &[],
            );
            child.default_chart_id = Some(wf.chart_id.clone());
            child.charts = vec![wf];
            save_and_cache_run(state, &child).await?;
            register_run_in_thread_atomic(state, owner_id, &child, false).await?;
            child
        };

        // Predicted vs actual comparison per market in `disp_ccy` (with pinned FX conversion so
        // SGD -> JPY confirmation reconciles accurately AND checks whether any limit flipped!)
        let disp_ccy = eff_ccy
            .as_deref()
            .unwrap_or(parent.reporting_currency.as_str());
        let fee_in_disp = if total_fee_in_preview_ccy > 1e-12 {
            convert_amount_via_run_fx(parent, total_fee_in_preview_ccy, fee_ccy_ref, disp_ccy)
                .unwrap_or_else(|| run_explicit_fee_in_ccy(&child, disp_ccy))
        } else {
            run_explicit_fee_in_ccy(&child, disp_ccy)
        };
        let predicted_delta = bound_preview
            .as_ref()
            .and_then(|p| p.predicted_effects_by_parent.get(&parent.run_id).copied())
            .and_then(|pred_raw| {
                convert_amount_via_run_fx(parent, pred_raw, preview_ccy_ref, disp_ccy)
            });
        let predicted_gross_delta = predicted_delta.map(|pd| pd + fee_in_disp);
        let actual_gross_delta = match (
            run_total_pnl(parent),
            run_total_pnl(&child),
            run_nav_in_ccy(parent, disp_ccy),
        ) {
            (Some(bp), Some(cp), Some(nav)) => Some((cp - bp) * nav),
            _ => None,
        };
        let actual_delta = actual_gross_delta.map(|g| g - fee_in_disp);
        let discrepancy = match (predicted_delta, actual_delta) {
            (Some(p), Some(a)) => Some(a - p),
            _ => None,
        };
        let tol_rep = actual_delta.map(|a| {
            let floor_t: f64 = if disp_ccy.eq_ignore_ascii_case("JPY") {
                2.0
            } else {
                0.10
            };
            floor_t.max(a.abs() * 2e-3)
        });

        // Check if even a small discrepancy flipped ANY active threshold rule on this market!
        let parent_pnl_pct = run_total_pnl(parent);
        let market_is_selloff = parent_pnl_pct.is_some_and(|p| p < -1e-9);
        let market_is_rebound = parent_pnl_pct.is_some_and(|p| p > 1e-9);
        let mut limit_flipped = false;
        let mut flipped_rule_note: Option<String> = None;
        if let (Some(pred_d), Some(act_d)) = (predicted_delta, actual_delta) {
            for rule in active_rules.iter().filter(|r| r.enabled) {
                let role_matches = match rule.market_role.as_deref().unwrap_or("all") {
                    "selloff" | "downturn" | "loss" => market_is_selloff,
                    "rebound" | "rally" | "upside" | "gain" => market_is_rebound,
                    _ => true,
                };
                if !role_matches || rule.unit != "reporting_money" {
                    continue;
                }
                let r_ccy = rule.currency.as_deref().unwrap_or(disp_ccy);
                let Some(thr_disp) =
                    convert_amount_via_run_fx(parent, rule.threshold_value, r_ccy, disp_ccy)
                else {
                    continue;
                };
                let (pred_pass, act_pass) = match rule.kind.as_str() {
                    "min_savings" | "min_delta_vs_baseline" => {
                        (pred_d + 1e-9 >= thr_disp, act_d + 1e-9 >= thr_disp)
                    }
                    "max_upside_cost" | "max_drag_vs_baseline" => (
                        (-pred_d).max(0.0) <= thr_disp + 1e-9,
                        (-act_d).max(0.0) <= thr_disp + 1e-9,
                    ),
                    _ => (true, true),
                };
                if pred_pass != act_pass {
                    limit_flipped = true;
                    flipped_rule_note = Some(format!(
                        "Limit '{}' flipped ({} predicted vs {} actual: predicted {} vs actual {}, limit {})",
                        rule.label,
                        if pred_pass { "PASS" } else { "FAIL" },
                        if act_pass { "PASS" } else { "FAIL" },
                        format_signed_money(pred_d, disp_ccy),
                        format_signed_money(act_d, disp_ccy),
                        format_money(thr_disp, disp_ccy)
                    ));
                    break;
                }
            }
        }

        let numeric_within_tol = match (discrepancy, tol_rep) {
            (Some(d), Some(tol)) => d.abs() <= tol,
            _ => false,
        };
        let (row_status, within_tolerance, cause, recovery_action, note) = if actual_delta.is_none()
        {
            (
                "failed".to_string(),
                false,
                Some("Engine did not return a modeled P&L for reconciliation.".to_string()),
                Some("Rerun this market after checking pinned market data.".to_string()),
                Some("Actual engine P&L unavailable for reconciliation.".to_string()),
            )
        } else if predicted_delta.is_none() {
            (
                "missing_prediction".to_string(),
                false,
                Some("No preview prediction was bound to this execution (e.g. legacy weights-only request).".to_string()),
                Some("Generate an account-aware sizing preview first so predicted and actual outcomes can be reconciled.".to_string()),
                Some("Missing preview prediction; cannot claim predicted-vs-actual verification.".to_string()),
            )
        } else if limit_flipped {
            let msg = flipped_rule_note.unwrap_or_else(|| {
                "A predicted-vs-actual difference flipped an active threshold limit.".to_string()
            });
            (
                "limit_flipped".to_string(),
                false,
                Some("Engine recomputation crossed an active threshold boundary relative to the linear preview.".to_string()),
                Some("Re-preview under the updated engine outputs or adjust size before acting.".to_string()),
                Some(msg),
            )
        } else if !numeric_within_tol {
            let p = predicted_delta.unwrap_or(0.0);
            let a = actual_delta.unwrap_or(0.0);
            let d = discrepancy.unwrap_or(0.0);
            let msg = format!(
                "Discrepancy detected: engine actual {} differs from preview {} by {} (tolerance {}).",
                format_signed_money(a, disp_ccy),
                format_signed_money(p, disp_ccy),
                format_signed_money(d, disp_ccy),
                format_money(tol_rep.unwrap_or(0.10), disp_ccy)
            );
            (
                "discrepancy".to_string(),
                false,
                Some("Factor bar refresh, rounding, or nonlinear repricing differed from the pinned additive preview.".to_string()),
                Some("Inspect the reloaded child comparison and re-preview if inputs changed.".to_string()),
                Some(msg),
            )
        } else {
            ("verified".to_string(), true, None, None, None)
        };

        predicted_vs_actual.push(MultiMarketPredictedVsActualRow {
            market_col_key: parent.run_id.clone(),
            market_label: parent.branch_label.clone(),
            parent_run_id: parent.run_id.clone(),
            child_run_id: child.run_id.clone(),
            predicted_delta_reporting: predicted_delta,
            actual_delta_reporting: actual_delta,
            discrepancy_reporting: discrepancy,
            within_tolerance,
            note,
            currency: Some(disp_ccy.to_string()),
            predicted_gross_delta_reporting: predicted_gross_delta,
            actual_gross_delta_reporting: actual_gross_delta,
            explicit_fee_reporting: Some(fee_in_disp),
            tolerance_reporting: tol_rep,
            status: row_status,
            limit_flipped,
            cause,
            recovery_action,
        });

        created_runs.push(child);
    }

    // Build a NEW comparison (never overwriting the original saved 6-case comparison!)
    let mut cmp_runs: Vec<AnalysisRunRecord> = Vec::new();
    for p in &base_parents {
        cmp_runs.push(p.clone());
    }
    for c in &created_runs {
        cmp_runs.push(c.clone());
    }
    let new_comparison = if cmp_runs.len() >= 2 {
        let cmp = compute_comparison_set(
            &cmp_runs,
            None,
            None,
            &CompareRequestOptions {
                display_currency: eff_ccy.clone(),
                comparison_mode: Some("matrix".to_string()),
                reference_run_id: ref_run_id_opt,
                threshold_rules: active_rules.clone(),
                lang: lang.to_string(),
                ..Default::default()
            },
        )?;
        if let Some(ref pv) = cmp.persisted_view {
            if effective_comparison_id.as_deref() != Some(pv.comparison_id.as_str()) {
                let pv_clone = pv.clone();
                let _ = mutate_thread_atomic(state, owner_id, &cmp.analysis_id, |th| {
                    upsert_thread_comparison(th, pv_clone.clone());
                })
                .await?;
            }
        }
        Some(Box::new(cmp))
    } else {
        None
    };

    // Honest multi-state verification status: NEVER claim "Engine-verified" when any market failed,
    // any prediction was missing, any discrepancy exceeded tolerance, any limit flipped, or any active
    // threshold rule failed!
    let any_limit_flipped = predicted_vs_actual.iter().any(|r| r.limit_flipped);
    let any_discrepancy = predicted_vs_actual
        .iter()
        .any(|r| !r.within_tolerance || r.status != "verified");
    let rules_failed_in_actual = new_comparison
        .as_deref()
        .and_then(|c| c.threshold_evaluation.as_deref())
        .is_some_and(|te| te.overall_status == "failed" || te.overall_status == "incomplete");
    let verification_status = if !partial_failures.is_empty() && created_runs.is_empty() {
        "failed".to_string()
    } else if !partial_failures.is_empty() {
        "partial_failure".to_string()
    } else if any_limit_flipped {
        "limit_flipped".to_string()
    } else if bound_preview.is_none() {
        "unverified_legacy".to_string()
    } else if any_discrepancy {
        "verified_with_discrepancies".to_string()
    } else if rules_failed_in_actual {
        "verified_with_rule_failure".to_string()
    } else {
        "verified".to_string()
    };

    let verification_summary = match (verification_status.as_str(), lang == "ja") {
        ("verified", true) => format!(
            "{size_label} を全 {} 市場で検証し、予測と実測が許容誤差内で一致・全条件を満たしました（$0・元の比較 `{}` は維持）。",
            base_parents.len(),
            effective_comparison_id.as_deref().unwrap_or("—")
        ),
        ("verified", false) => format!(
            "Verified {size_label} across {} market(s): engine outcomes matched preview within tolerance and satisfied all active limits ($0; original comparison `{}` intact).",
            base_parents.len(),
            effective_comparison_id.as_deref().unwrap_or("—")
        ),
        ("limit_flipped", true) => format!(
            "{size_label} のエンジン再計算は完了しましたが、予測との差異により閾値判定が反転しました（検証通過ではありません）。"
        ),
        ("limit_flipped", false) => format!(
            "Engine run completed for {size_label}, but a predicted-vs-actual difference flipped an active threshold verdict (not a verified pass)."
        ),
        ("verified_with_rule_failure", true) => format!(
            "{size_label} のエンジン計算は完了しましたが、実測結果はいずれかのユーザー条件を満たしていません（計算完了と条件適合は分離しています）。"
        ),
        ("verified_with_rule_failure", false) => format!(
            "Engine run completed for {size_label}, but actual net outcomes did not satisfy all active limits (engine completion does not imply limit pass)."
        ),
        ("verified_with_discrepancies", true) => format!(
            "{size_label} のエンジン計算は完了しましたが、予測値との差異または予測欠落が検出されました（無条件の検証通過ではありません）。"
        ),
        ("verified_with_discrepancies", false) => format!(
            "Engine run completed for {size_label} with predicted-vs-actual discrepancies or missing predictions (not an unconditional verified pass)."
        ),
        ("partial_failure", true) => format!(
            "{size_label} は一部市場で失敗しました（成功 {} 件・失敗 {} 件）。欠落市場のみ再実行して回復できます。",
            created_runs.len(),
            partial_failures.len()
        ),
        ("partial_failure", false) => format!(
            "Partial execution for {size_label}: {} market(s) succeeded, {} failed. Retry the same request to resume only the missing market(s).",
            created_runs.len(),
            partial_failures.len()
        ),
        ("unverified_legacy", true) => format!(
            "{size_label} をレガシー・ウェイト指定で実行しました（口座別の検証済みプレビューとは紐づいていません）。"
        ),
        ("unverified_legacy", false) => format!(
            "Executed {size_label} via legacy weights-only path (no bound preview or account-level verification)."
        ),
        (_, true) => format!("{size_label} の全市場テストは失敗しました（作成件数 0）。"),
        (_, false) => format!("Multi-market test failed for {size_label} (0 child runs created)."),
    };

    let discrepancy_lines: Vec<String> = predicted_vs_actual
        .iter()
        .filter_map(|row| {
            row.note.as_ref().map(|n| {
                let rec_s = row
                    .recovery_action
                    .as_deref()
                    .map(|r| format!(" Recovery: {r}"))
                    .unwrap_or_default();
                format!("- **{} [{}]:** {n}{rec_s}", row.market_label, row.status)
            })
        })
        .collect();
    let failure_lines: Vec<String> = partial_failures
        .iter()
        .map(|f| format!("- **Failed:** {f}"))
        .collect();
    let mut issue_block = String::new();
    if !failure_lines.is_empty() {
        issue_block.push_str(if lang == "ja" {
            "\n**失敗した市場:**\n"
        } else {
            "\n**Failed Markets:**\n"
        });
        issue_block.push_str(&failure_lines.join("\n"));
        issue_block.push('\n');
    }
    if !discrepancy_lines.is_empty() {
        issue_block.push_str(if lang == "ja" {
            "\n**予測値と実測値の照合注意:**\n"
        } else {
            "\n**Predicted vs. Actual Reconciliation Issues:**\n"
        });
        issue_block.push_str(&discrepancy_lines.join("\n"));
        issue_block.push('\n');
    }

    let summary_markdown = format!(
        "**{verification_summary}** Completed: {} ({} idempotent reuse), partial failures: {}.{issue_block}\n{}",
        created_runs.len(),
        idempotent_hits,
        partial_failures.len(),
        new_comparison
            .as_ref()
            .map(|c| c.summary_markdown.as_str())
            .unwrap_or("")
    );

    Ok(MultiMarketSizeTestOutcome {
        original_comparison_id: effective_comparison_id,
        preview_id: bound_preview.as_ref().map(|p| p.preview_id.clone()),
        preview_digest: bound_preview.as_ref().map(|p| p.preview_digest.clone()),
        new_comparison,
        created_runs,
        predicted_vs_actual,
        verification_status,
        verification_summary,
        idempotent_hits,
        partial_failures,
        summary_markdown,
        actual_cost_usd: 0.0,
    })
}

/// Unified request input for resolving, re-rendering, or persisting an ordered comparison view
/// (shared across HTTP `/api/analysis/compare`, HTTP `/api/analysis/visualize`, MCP
/// `compare_analyses`, MCP `visualize_analysis`, and `ask_analysis`).
#[derive(Debug, Clone, Default)]
pub struct ResolveComparisonInput {
    pub comparison_id: Option<String>,
    pub analysis_id: Option<String>,
    pub run_ids: Vec<String>,
    pub baseline_run_id: Option<String>,
    pub target_run_id: Option<String>,
    pub reference_run_id: Option<String>,
    pub reporting_currency: Option<String>,
    pub top_n: Option<usize>,
    pub ranking_mode: Option<String>,
    pub group_by: Option<String>,
    pub factor_method: Option<String>,
    pub expand_other: Option<bool>,
    pub swap: bool,
    pub selected_mark_id: Option<String>,
    pub comparison_mode: Option<String>,
    pub sort_metric: Option<String>,
    pub asks_why_interaction: bool,
    pub threshold_rules: Option<Vec<ComparisonThresholdRule>>,
    pub threshold_mutation: Option<ThresholdRuleMutation>,
    pub sizing_request: Option<PositionSizingRequest>,
    pub expected_settings_version: Option<u64>,
    pub client_tab_id: Option<String>,
    pub preview_id: Option<String>,
    pub is_preview: bool,
    pub language: Option<String>,
    /// When `false` (e.g. `visualize_analysis` or read-only inspection), NEVER mutates or
    /// overwrites saved thread comparison membership.
    pub persist: bool,
}

/// Shared comparison resolution service honoring exact membership vs. pair-focus separation:
/// - Opening by `comparison_id` resolves the ENTIRE saved ordered `run_ids` set (up to 6 runs),
///   reporting expired/missing IDs without silent substitution.
/// - Passing `baseline_run_id`/`target_run_id` alongside `comparison_id` focuses the active pair
///   WITHOUT dropping or overwriting the remaining saved runs.
/// - Passing a different explicit `run_ids` list allocates a new `comparison_id` instead of
///   clobbering an existing saved comparison.
pub async fn resolve_comparison_view(
    state: &AppState,
    owner_id: &str,
    req: ResolveComparisonInput,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    let mut persisted_defaults: Option<PersistedComparisonView> = None;
    if let Some(ref cid) = req.comparison_id {
        if let Some(ref aid) = req.analysis_id {
            if let Some(th) = state
                .store
                .get_analysis_thread(owner_id, aid)
                .await
                .map_err(map_store_error)?
            {
                persisted_defaults = th.comparisons.into_iter().find(|c| c.comparison_id == *cid);
            }
        }
        if persisted_defaults.is_none() {
            let threads = state
                .store
                .list_analysis_threads(owner_id)
                .await
                .map_err(map_store_error)?;
            for th in threads {
                if let Some(found) = th.comparisons.into_iter().find(|c| c.comparison_id == *cid) {
                    persisted_defaults = Some(found);
                    break;
                }
            }
        }
        if persisted_defaults.is_none()
            && req.baseline_run_id.is_none()
            && req.target_run_id.is_none()
            && req.run_ids.is_empty()
        {
            return Err(ApiError::not_found(format!(
                "Persisted comparison '{cid}' not found or expired."
            )));
        }
    }

    let lang = req
        .language
        .as_deref()
        .or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.language.as_deref())
        })
        .unwrap_or("en")
        .to_string();

    let mut runs: Vec<AnalysisRunRecord> = Vec::new();
    let mut stale_missing: Vec<String> = Vec::new();
    let mut resolved_base_id = req.baseline_run_id.clone();
    let mut resolved_targ_id = req.target_run_id.clone();
    let mut membership_changed_from_saved = false;

    if !req.run_ids.is_empty() {
        let mut seen = Vec::new();
        for rid in req.run_ids.iter().take(6) {
            if seen.contains(rid) {
                continue;
            }
            seen.push(rid.clone());
            if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                runs.push(r);
            } else {
                stale_missing.push(rid.clone());
            }
        }
        if let Some(ref bid) = req.baseline_run_id {
            if !runs.iter().any(|r| &r.run_id == bid) && runs.len() < 6 {
                if let Some(b) = get_cached_analysis_run(state, owner_id, bid).await? {
                    runs.insert(0, b);
                } else if !stale_missing.contains(bid) {
                    stale_missing.push(bid.clone());
                }
            }
        }
        if let Some(ref tid) = req.target_run_id {
            if !runs.iter().any(|r| &r.run_id == tid) && runs.len() < 6 {
                if let Some(t) = get_cached_analysis_run(state, owner_id, tid).await? {
                    runs.push(t);
                } else if !stale_missing.contains(tid) {
                    stale_missing.push(tid.clone());
                }
            }
        }
        if let Some(ref pv) = persisted_defaults {
            let new_ids: Vec<String> = runs.iter().map(|r| r.run_id.clone()).collect();
            if pv.run_ids != new_ids {
                membership_changed_from_saved = true;
            }
        }
    } else if let Some(ref pv) = persisted_defaults {
        // ALWAYS restore the ENTIRE saved membership (up to 6 runs), preserving exact order.
        // Any explicit baseline_run_id / target_run_id focuses the pair without shrinking membership.
        let ids_to_load: Vec<String> = if pv.run_ids.len() >= 2 {
            pv.run_ids.clone()
        } else {
            vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
        };
        for rid in &ids_to_load {
            if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                runs.push(r);
            } else {
                stale_missing.push(rid.clone());
            }
        }
        if resolved_base_id.is_none() {
            resolved_base_id = Some(pv.baseline_run_id.clone());
        }
        if resolved_targ_id.is_none() {
            resolved_targ_id = Some(pv.target_run_id.clone());
        }
    } else if let (Some(bid), Some(tid)) = (&req.baseline_run_id, &req.target_run_id) {
        let b = get_cached_analysis_run(state, owner_id, bid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Baseline analysis run '{bid}' not found or inaccessible."
                ))
            })?;
        let t = get_cached_analysis_run(state, owner_id, tid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Target analysis run '{tid}' not found or inaccessible."
                ))
            })?;
        runs.push(b);
        runs.push(t);
    } else if let Some(ref aid) = req.analysis_id {
        let (_, all) = load_reconciled_thread_with_runs(state, owner_id, aid).await?;
        for r in all
            .into_iter()
            .filter(|r| matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf))
            .take(6)
        {
            runs.push(r);
        }
    }

    if runs.len() < 2 {
        let stale_msg = if stale_missing.is_empty() {
            String::new()
        } else {
            format!(
                " Missing or expired run ID(s): {} (never silently substituted).",
                stale_missing.join(", ")
            )
        };
        return Err(ApiError::not_found(format!(
            "Comparison requires at least 2 accessible analysis runs.{stale_msg}"
        )));
    }

    let existing_cmp_id = if req.swap || membership_changed_from_saved {
        None
    } else {
        req.comparison_id.clone()
    };
    let cmp_mode = req.comparison_mode.clone().or_else(|| {
        if membership_changed_from_saved {
            None
        } else {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.comparison_mode.clone())
        }
    });
    let ref_run_id = req.reference_run_id.clone().or_else(|| {
        persisted_defaults
            .as_ref()
            .and_then(|p| p.reference_run_id.clone())
    });
    let existing_rules = persisted_defaults
        .as_ref()
        .map(|p| p.threshold_rules.clone())
        .unwrap_or_default();
    let existing_prev_rules = persisted_defaults
        .as_ref()
        .map(|p| p.previous_threshold_rules.clone())
        .unwrap_or_default();
    let existing_prev_ver = persisted_defaults
        .as_ref()
        .and_then(|p| p.previous_settings_version);
    let cur_settings_ver = persisted_defaults
        .as_ref()
        .map(|p| p.settings_version.max(1))
        .unwrap_or(1);
    let eff_ccy_for_rules = req
        .reporting_currency
        .clone()
        .or_else(|| {
            persisted_defaults
                .as_ref()
                .map(|p| p.reporting_currency.clone())
        })
        .unwrap_or_else(|| {
            runs.last()
                .map(|r| r.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string())
        });

    if let Some(exp) = req.expected_settings_version {
        if exp != cur_settings_ver {
            return Err(ApiError::conflict(format!(
                "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_settings_ver}. Reload to sync."
            )));
        }
    }

    let eff_is_preview = req.is_preview
        || req
            .threshold_mutation
            .as_ref()
            .is_some_and(|m| m.is_preview);

    let (rules, limit_changes, next_ver, next_prev_rules, next_prev_ver, _rules_mutated) =
        if let Some(ref mut_req) = req.threshold_mutation {
            let (next_r, chg, changed) = apply_threshold_mutation(
                &existing_rules,
                &existing_prev_rules,
                cur_settings_ver,
                mut_req,
                &eff_ccy_for_rules,
            )?;
            if eff_is_preview {
                (
                    next_r,
                    chg,
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            } else if changed {
                (
                    next_r,
                    chg,
                    cur_settings_ver + 1,
                    existing_rules,
                    Some(cur_settings_ver),
                    true,
                )
            } else {
                (
                    next_r,
                    chg,
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            }
        } else if let Some(ref incoming) = req.threshold_rules {
            // Protect against silent deletion on empty list; require explicit `clear_all` op!
            if incoming.is_empty() {
                (
                    existing_rules,
                    Vec::new(),
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            } else {
                let mut_req = ThresholdRuleMutation {
                    op: "replace_all".to_string(),
                    rule_id: None,
                    rules: incoming.clone(),
                    expected_settings_version: req.expected_settings_version,
                    is_preview: eff_is_preview,
                };
                let (next_r, chg, changed) = apply_threshold_mutation(
                    &existing_rules,
                    &existing_prev_rules,
                    cur_settings_ver,
                    &mut_req,
                    &eff_ccy_for_rules,
                )?;
                if eff_is_preview || !req.persist {
                    (
                        next_r,
                        chg,
                        cur_settings_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                } else if changed {
                    (
                        next_r,
                        chg,
                        cur_settings_ver + 1,
                        existing_rules,
                        Some(cur_settings_ver),
                        true,
                    )
                } else {
                    (
                        next_r,
                        chg,
                        cur_settings_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                }
            }
        } else {
            (
                existing_rules,
                Vec::new(),
                cur_settings_ver,
                existing_prev_rules,
                existing_prev_ver,
                false,
            )
        };

    let source_cmp_id_for_preview = if eff_is_preview {
        persisted_defaults.as_ref().map(|p| p.comparison_id.clone())
    } else {
        None
    };

    // Recover explicit preview_id into sizing_request when caller passed `preview_id` without a fresh sizing_request!
    let eff_sizing_request = if req.sizing_request.is_some() {
        req.sizing_request.clone()
    } else if let Some(ref pid) = req.preview_id {
        if let Some(rec) =
            lookup_sizing_preview_durable(state, owner_id, pid, existing_cmp_id.as_deref()).await
        {
            if rec.expires_at > Utc::now() && rec.settings_version == next_ver {
                let mut sreq = rec.sizing_request;
                if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                    sreq.size_currency = rec.currency;
                }
                Some(sreq)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let opts = CompareRequestOptions {
        display_currency: req.reporting_currency.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .map(|p| p.reporting_currency.clone())
        }),
        top_n: req
            .top_n
            .or_else(|| persisted_defaults.as_ref().and_then(|p| p.top_n)),
        ranking_mode: req
            .ranking_mode
            .clone()
            .or_else(|| {
                persisted_defaults
                    .as_ref()
                    .and_then(|p| p.ranking_mode.clone())
            })
            .unwrap_or_else(|| "abs_delta".to_string()),
        group_by: req
            .group_by
            .clone()
            .or_else(|| {
                persisted_defaults.as_ref().map(|p| {
                    if p.active_tab == "factors" {
                        "factor".to_string()
                    } else {
                        "holding".to_string()
                    }
                })
            })
            .unwrap_or_else(|| "holding".to_string()),
        factor_method: req
            .factor_method
            .clone()
            .or_else(|| {
                persisted_defaults
                    .as_ref()
                    .and_then(|p| p.factor_method.clone())
            })
            .unwrap_or_else(|| "direct".to_string()),
        expand_other: req.expand_other.unwrap_or_else(|| {
            persisted_defaults
                .as_ref()
                .is_some_and(|p| p.expand_other && !req.swap)
        }),
        swap: req.swap,
        selected_mark_id: req.selected_mark_id.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.selected_mark_id.clone())
        }),
        existing_comparison_id: existing_cmp_id,
        comparison_mode: cmp_mode,
        sort_metric: req.sort_metric.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.sort_metric.clone())
        }),
        asks_why_interaction: req.asks_why_interaction,
        stale_or_missing_run_ids: stale_missing,
        reference_run_id: ref_run_id,
        threshold_rules: rules,
        limit_changes,
        settings_version: next_ver,
        previous_threshold_rules: next_prev_rules,
        previous_settings_version: next_prev_ver,
        is_preview: eff_is_preview,
        source_comparison_id: source_cmp_id_for_preview,
        sizing_request: eff_sizing_request.clone(),
        lang,
    };

    let mut cmp = compute_comparison_set(
        &runs,
        resolved_base_id.as_deref(),
        resolved_targ_id.as_deref(),
        &opts,
    )?;

    if _rules_mutated {
        if let Some(ref cid) = cmp.comparison_id {
            state
                .analysis_review_cache
                .clear_tab_previews_for_comparison(owner_id, cid);
        }
    }
    let registered_preview = if let Some(ref sreq) = eff_sizing_request {
        register_sizing_preview_from_comparison(
            state,
            owner_id,
            &mut cmp,
            &runs,
            sreq,
            next_ver,
            req.client_tab_id
                .as_deref()
                .or(sreq.client_tab_id.as_deref()),
        )
    } else if cmp.position_sizing.is_some() {
        let default_req = PositionSizingRequest::default();
        register_sizing_preview_from_comparison(
            state,
            owner_id,
            &mut cmp,
            &runs,
            &default_req,
            next_ver,
            req.client_tab_id.as_deref(),
        )
    } else {
        None
    };

    if req.persist && !eff_is_preview {
        if let Some(ref pv) = cmp.persisted_view {
            let mut pv_clone = pv.clone();
            if let Some(ref rec) = registered_preview {
                pv_clone.persisted_previews.push(rec.clone());
            }
            let _ = mutate_thread_atomic(state, owner_id, &cmp.analysis_id, |th| {
                upsert_thread_comparison(th, pv_clone.clone());
            })
            .await?;
        }
    } else if let Some(ref rec) = registered_preview {
        persist_sizing_preview_durable(state, owner_id, rec).await;
    }

    Ok(cmp)
}

/// Compare an ordered set of 2–6 runs (`[A, B, ...]`) with automatic 2×2 matched matrix,
/// multi-case ranking, distinguishable branch captions, missing-cell offers, and A -> B bridge.
pub fn compare_analysis_set_with_options(
    runs: &[AnalysisRunRecord],
    explicit_baseline_id: Option<&str>,
    explicit_target_id: Option<&str>,
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    compute_comparison_set(runs, explicit_baseline_id, explicit_target_id, opts)
}

/// Compare two ordered runs (`baseline` -> `target`) plus optional extra runs with full Phase 75
/// reconciled holdings & factor breakdowns, comparability diagnostics, and A -> B bridge charts.
pub fn compare_analysis_runs_with_options(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    compute_ordered_comparison(baseline, target, extra_runs, opts)
}

/// Compare 2–4 pinned runs side by side on matched scales with reporting losses, percentages,
/// percentage-point deltas, and reconciled holding & factor driver bridges.
pub fn compare_analysis_runs_impl(
    runs: &[AnalysisRunRecord],
    display_currency: Option<&str>,
    lang: &str,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    if runs.len() < 2 {
        return Err(ApiError::bad_request(
            "Comparison requires at least 2 analysis runs.",
        ));
    }
    let baseline = &runs[0];
    let target = runs.last().unwrap();
    let extras = if runs.len() > 2 {
        &runs[1..runs.len() - 1]
    } else {
        &[]
    };
    let opts = CompareRequestOptions {
        display_currency: display_currency.map(str::to_string),
        lang: lang.to_string(),
        ..Default::default()
    };
    compute_ordered_comparison(baseline, target, extras, &opts)
}

fn build_explain_tickers_answer(
    run: &AnalysisRunRecord,
    tickers: &[String],
    selected_id: Option<&str>,
    ccy: &str,
    lang: &str,
) -> (String, Vec<TraceableFact>) {
    let nav_c = run
        .nav_reporting
        .and_then(|n| translate_run_amount(run, n, ccy).map(|(v, _, _)| v));
    let pnl = run.payload.get("portfolio_pnl");
    let total_pnl = pnl
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let by_tk_tot = pnl
        .and_then(|p| p.get("by_ticker_total"))
        .and_then(Value::as_object);
    let by_tk_fac = pnl
        .and_then(|p| p.get("by_ticker_factor"))
        .and_then(Value::as_object);
    let betas_map = run
        .payload
        .get("ticker_betas_rel")
        .and_then(Value::as_object);
    let risk_pts = run
        .payload
        .get("risk_analytics")
        .or(Some(&run.payload))
        .and_then(|r| r.get("risk_vs_capital"))
        .and_then(Value::as_array);

    let mut targets: Vec<String> = tickers.to_vec();
    if let Some(sel) = selected_id {
        let su = sel.trim().to_ascii_uppercase();
        if !su.is_empty()
            && !su.starts_with("__")
            && !su.starts_with("CELL_")
            && !targets.contains(&su)
        {
            targets.push(su);
        }
    }
    if targets.is_empty() {
        // Default to top 3 loss drivers
        if let Some(m) = by_tk_tot {
            let mut pairs: Vec<(String, f64)> = m
                .iter()
                .filter_map(|(k, v)| v.as_f64().map(|fv| (k.clone(), fv)))
                .collect();
            pairs.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
            for (k, _) in pairs.into_iter().take(3) {
                targets.push(k);
            }
        }
    }

    let mut md = String::new();
    let mut rows = Vec::new();
    for tk in &targets {
        let weight = run.holdings_weights.get(tk).copied().unwrap_or(0.0);
        let tk_loss = by_tk_tot
            .and_then(|m| m.get(tk))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let tk_fac = by_tk_fac
            .and_then(|m| m.get(tk))
            .and_then(Value::as_f64)
            .unwrap_or(tk_loss);
        let implied_ret = if weight.abs() > 1e-8 {
            tk_loss / weight
        } else {
            0.0
        };
        let share_of_loss = if total_pnl.abs() > 1e-8 {
            tk_loss / total_pnl
        } else {
            0.0
        };
        let rpt = risk_pts.and_then(|arr| {
            arr.iter()
                .find(|p| p.get("ticker").and_then(Value::as_str) == Some(tk.as_str()))
        });
        let risk_share = rpt
            .and_then(|p| p.get("risk_contribution_share"))
            .and_then(Value::as_f64);
        let mctr = rpt
            .and_then(|p| p.get("marginal_risk"))
            .and_then(Value::as_f64);
        let ratio = rpt
            .and_then(|p| p.get("risk_to_capital_ratio"))
            .and_then(Value::as_f64);
        let money = nav_c.map(|n| format_signed_money(tk_loss * n, ccy));

        let mut beta_terms = Vec::new();
        if let Some(bobj) = betas_map.and_then(|m| m.get(tk)).and_then(Value::as_object) {
            let mut contribs: Vec<(String, f64, f64, f64)> = bobj
                .iter()
                .filter_map(|(fk, bv)| {
                    let b = bv.as_f64()?;
                    let sh = run.factor_shocks.get(fk).copied().unwrap_or(0.0);
                    let c = weight * b * sh;
                    if c.abs() > 1e-5 {
                        Some((fk.clone(), b, sh, c))
                    } else {
                        None
                    }
                })
                .collect();
            contribs.sort_by(|a, b| b.3.abs().total_cmp(&a.3.abs()));
            for (fk, b, sh, c) in contribs.into_iter().take(4) {
                beta_terms.push(format!(
                    "{fk}: β={b:+.2} × shock {} → {:+.2}%",
                    format_factor_val(&fk, sh),
                    c * 100.0
                ));
            }
        }

        if lang == "ja" {
            md.push_str(&format!(
                "### `{tk}`\n- **構成比:** {:.2}% / **構造リスク寄与 (Euler CCTR):** {} (リスク/資本比 {})\n- **シナリオ損益:** **{:+.2}%**{}（ポートフォリオ総損益 {:+.2}% の **{:.1}%**；銘柄想定リターン {:+.2}% = {:.2}% × {:+.2}%）\n",
                weight * 100.0,
                risk_share.map(|r| format!("{:.2}%", r * 100.0)).unwrap_or_else(|| "—".into()),
                ratio.map(|r| format!("{r:.2}×")).unwrap_or_else(|| "—".into()),
                tk_loss * 100.0,
                money.as_deref().map(|m| format!(" ({m})")).unwrap_or_default(),
                total_pnl * 100.0,
                share_of_loss * 100.0,
                implied_ret * 100.0,
                weight * 100.0,
                implied_ret * 100.0,
            ));
        } else {
            md.push_str(&format!(
                "### `{tk}`\n- **Capital weight:** {:.2}% · **Structural risk contribution (Euler CCTR):** {} (Risk/Capital ratio: {}, MCTR: {})\n- **Scenario loss contribution:** **{:+.2}%**{} (**{:.1}%** of total scenario P&L {:+.2}%; calculation: weight {:.2}% × implied move {:+.2}% = {:+.2}%, factor component {:+.2}%)\n",
                weight * 100.0,
                risk_share.map(|r| format!("{:.2}%", r * 100.0)).unwrap_or_else(|| "—".into()),
                ratio.map(|r| format!("{r:.2}×")).unwrap_or_else(|| "—".into()),
                mctr.map(|m| format!("{:.2}%", m * 100.0)).unwrap_or_else(|| "—".into()),
                tk_loss * 100.0,
                money.as_deref().map(|m| format!(" ({m})")).unwrap_or_default(),
                share_of_loss * 100.0,
                total_pnl * 100.0,
                weight * 100.0,
                implied_ret * 100.0,
                tk_loss * 100.0,
                tk_fac * 100.0,
            ));
        }
        if !beta_terms.is_empty() {
            md.push_str(&format!(
                "- **Top factor β × shock terms:** {}\n",
                beta_terms.join(" · ")
            ));
        }
        rows.push(TraceableCalculationRow {
            item: tk.clone(),
            value: tk_loss,
            display: format!(
                "{:+.2}%{} (weight {:.2}%, risk share {})",
                tk_loss * 100.0,
                money
                    .as_deref()
                    .map(|m| format!(" / {m}"))
                    .unwrap_or_default(),
                weight * 100.0,
                risk_share
                    .map(|r| format!("{:.2}%", r * 100.0))
                    .unwrap_or_else(|| "n/a".into()),
            ),
            detail: beta_terms.join("; "),
        });
    }

    // Explicit note distinguishing structural risk contribution from scenario attribution
    if lang == "ja" {
        md.push_str("\n> *注: 構造リスク寄与（Euler CCTR）は共分散行列に基づく年率ボラティリティ寄与であり、特定シナリオの損益寄与（ウェイト × ファクターβ × ショック）とは異なる指標です。*\n");
    } else {
        md.push_str("\n> *Note: Structural risk contribution (Euler CCTR = w_i × MCTR_i / σ_p) measures volatility share from the Ledoit–Wolf factor+idiosyncratic covariance matrix, distinct from scenario P&L attribution (w_i × Σ β_{i,k}·shock_k).*\n");
    }

    let facts = vec![TraceableFact {
        label: format!("Holding calculation ({})", targets.join(" vs ")),
        value_display: format!(
            "Total scenario P&L {:+.2}%{}",
            total_pnl * 100.0,
            nav_c
                .map(|n| format!(" ({})", format_signed_money(total_pnl * n, ccy)))
                .unwrap_or_default()
        ),
        run_id: run.run_id.clone(),
        metric: "by_ticker_total & risk_contribution_share".to_string(),
        formula: "Scenario_i = w_i * r_i(shocks); RiskShare_i = (w_i * MCTR_i) / sigma_p"
            .to_string(),
        denominator: nav_c.map(|n| format!("Pinned NAV {}", format_money(n, ccy))),
        sign_convention: "Negative = loss; Risk/Capital > 1.0x means above-average marginal risk"
            .to_string(),
        currency: ccy.to_string(),
        horizon: run.horizon_label.clone(),
        exclusions: run.warnings.clone(),
        rows,
    }];

    (md, facts)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskAnalysisInput {
    pub prompt: String,
    #[serde(default)]
    pub analysis_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub comparison_id: Option<String>,
    #[serde(default)]
    pub expected_thread_version: Option<u64>,
    #[serde(default)]
    pub expected_settings_version: Option<u64>,
    #[serde(default)]
    pub threshold_mutation: Option<ThresholdRuleMutation>,
    #[serde(default)]
    pub sizing_request: Option<PositionSizingRequest>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub client_tab_id: Option<String>,
    #[serde(default)]
    pub is_preview: bool,
    #[serde(default)]
    pub confirm_multi_market_test: bool,
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub selected_id: Option<String>,
    #[serde(default)]
    pub selected_cell: Option<(usize, usize)>,
    #[serde(default)]
    pub selection_context: Option<SelectionContext>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub scoped_unlock_factors: Vec<String>,
    #[serde(default)]
    pub allow_paid_review: bool,
    #[serde(default)]
    pub allow_search: bool,
    #[serde(default)]
    pub max_approved_cost_usd: Option<f64>,
    #[serde(default)]
    pub client_surface: Option<String>,
}

/// Resolve a branch run within a thread from a natural-language hint (`"original"`,
/// `"last_edit"`, `"gemini"`, `"previous"`). Never falls back to an unrelated portfolio.
fn resolve_thread_branch_by_hint(
    thread_runs: &[AnalysisRunRecord],
    active_run: &AnalysisRunRecord,
    hint: &str,
) -> Option<AnalysisRunRecord> {
    let is_reviewed = |cand: &AnalysisRunRecord| {
        let lbl = cand.branch_label.to_ascii_lowercase();
        lbl.contains("review")
            || lbl.contains("gemini")
            || cand.operation_kind == AnalysisOperationKind::ReviewAndRerun
    };
    match hint {
        "original" => thread_runs.first().cloned(),
        "last_edit" => thread_runs
            .iter()
            .rev()
            .find(|cand| {
                let lbl = cand.branch_label.to_ascii_lowercase();
                matches!(
                    cand.analysis_kind,
                    AnalysisKind::Stress | AnalysisKind::WhatIf
                ) && !is_reviewed(cand)
                    && (lbl.contains("edit") || cand.branch_label.contains("編集"))
            })
            .or_else(|| {
                thread_runs.iter().rev().find(|cand| {
                    matches!(
                        cand.analysis_kind,
                        AnalysisKind::Stress | AnalysisKind::WhatIf
                    ) && !is_reviewed(cand)
                        && cand.operation_kind == AnalysisOperationKind::Branch
                })
            })
            .cloned(),
        "gemini" => thread_runs
            .iter()
            .rev()
            .find(|cand| is_reviewed(cand))
            .cloned(),
        "previous" => {
            if let Some(ref pid) = active_run.parent_run_id {
                if let Some(p) = thread_runs.iter().find(|r| &r.run_id == pid) {
                    return Some(p.clone());
                }
            }
            thread_runs
                .iter()
                .position(|r| r.run_id == active_run.run_id)
                .and_then(|pos| pos.checked_sub(1))
                .and_then(|idx| thread_runs.get(idx))
                .cloned()
        }
        _ => None,
    }
}

/// Build a concise read-only clarification when explicit prompt text and explicit API
/// `reporting_currency` genuinely disagree (never creates a run or mutates financial state).
fn build_currency_conflict_clarification(
    text_ccy: &str,
    arg_ccy: &str,
    prompt: &str,
    lang: &str,
) -> ClarificationPrompt {
    let question = if lang == "ja" {
        format!(
            "プロンプトでは **{text_ccy}** が指定されていますが、API引数の `reporting_currency` には **{arg_ccy}** が指定されています。どちらの表示通貨で回答しますか？（前提や保有は変更しません）"
        )
    } else {
        format!(
            "Your prompt specifies **{text_ccy}**, while the explicit `reporting_currency` argument specifies **{arg_ccy}**. Which display currency should be used? (Zero runs created; no assumptions changed.)"
        )
    };
    ClarificationPrompt {
        question,
        options: vec![
            ClarificationOption {
                id: format!("currency_{text_ccy}"),
                label: if lang == "ja" {
                    format!("{text_ccy} 建てで表示")
                } else {
                    format!("Use {text_ccy}")
                },
                description: format!("Display all metrics, tables, and charts in {text_ccy}."),
                follow_up_prompt: format!("{prompt} (display in {text_ccy})"),
            },
            ClarificationOption {
                id: format!("currency_{arg_ccy}"),
                label: if lang == "ja" {
                    format!("{arg_ccy} 建てで表示")
                } else {
                    format!("Use {arg_ccy}")
                },
                description: format!("Display all metrics, tables, and charts in {arg_ccy}."),
                follow_up_prompt: format!("{prompt} (display in {arg_ccy})"),
            },
        ],
    }
}

/// Unified bilingual "Ask Nami" dispatcher shared by HTTP `/api/analysis/ask` and MCP `ask_analysis`.
/// Heap-boxed at the outer boundary to keep async stack frames compact in debug and release builds.
pub async fn ask_analysis(
    state: &AppState,
    owner_id: &str,
    input: AskAnalysisInput,
) -> std::result::Result<AskAnalysisResponse, ApiError> {
    Box::pin(ask_analysis_inner(state, owner_id, input)).await
}

async fn ask_analysis_inner(
    state: &AppState,
    owner_id: &str,
    input: AskAnalysisInput,
) -> std::result::Result<AskAnalysisResponse, ApiError> {
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(ApiError::bad_request("Prompt cannot be empty."));
    }
    let lang = detect_language(prompt).to_string();
    let surface = input
        .client_surface
        .clone()
        .unwrap_or_else(|| "api".to_string());

    // Merge typed SelectionContext with legacy `run_id`, `analysis_id`, `selected_id`, `selected_cell`.
    let eff_run_id = input.run_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.run_id.clone())
    });
    let eff_analysis_id = input.analysis_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.analysis_id.clone())
    });
    let eff_comparison_id = input.comparison_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.comparison_id.clone())
    });
    let eff_selected_id = input.selected_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.mark_id.clone())
    });
    let eff_selected_cell = input.selected_cell.or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.row_idx.zip(sc.col_idx))
    });

    // Pre-parse before creating any new fresh run so ambiguous scenarios or unsupported
    // requests clarify/refuse WITHOUT creating phantom runs!
    let pre_parsed =
        parse_analysis_prompt(prompt, &[], eff_selected_id.as_deref(), eff_selected_cell);

    // 1. Resolve explicit parent run / thread OR bootstrap a fresh pinned origin run
    let (mut thread, active_run, bootstrapped_fresh) = if let Some(ref rid) = eff_run_id {
        let run = get_cached_analysis_run(state, owner_id, rid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!("Analysis run '{rid}' not found or expired."))
            })?;
        let th = state
            .store
            .get_analysis_thread(owner_id, &run.analysis_id)
            .await
            .map_err(map_store_error)?
            .unwrap_or_else(|| AnalysisThreadRecord {
                analysis_id: run.analysis_id.clone(),
                owner_id: owner_id.to_string(),
                title: run.scope_label.clone(),
                language: lang.clone(),
                active_run_id: run.run_id.clone(),
                active_chart_id: run.default_chart_id.clone(),
                active_currency: run.reporting_currency.clone(),
                run_ids: vec![run.run_id.clone()],
                turns: Vec::new(),
                comparisons: Vec::new(),
                version: 1,
                created_at: run.created_at,
                updated_at: Utc::now(),
            });
        (th, run, false)
    } else if let Some(ref aid) = eff_analysis_id {
        let th = state
            .store
            .get_analysis_thread(owner_id, aid)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| ApiError::not_found(format!("Analysis thread '{aid}' not found.")))?;
        let run = get_cached_analysis_run(state, owner_id, &th.active_run_id)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Active run '{}' for analysis '{aid}' expired or deleted.",
                    th.active_run_id
                ))
            })?;
        (th, run, false)
    } else if let Some(ref cid) = eff_comparison_id {
        let threads = state
            .store
            .list_analysis_threads(owner_id)
            .await
            .map_err(map_store_error)?;
        let found_th = threads
            .into_iter()
            .find(|t| t.comparisons.iter().any(|c| c.comparison_id == *cid))
            .ok_or_else(|| {
                ApiError::not_found(format!("Saved comparison '{cid}' not found or expired."))
            })?;
        let target_rid = found_th
            .comparisons
            .iter()
            .find(|c| c.comparison_id == *cid)
            .map(|c| c.baseline_run_id.clone())
            .unwrap_or_else(|| found_th.active_run_id.clone());
        let run = get_cached_analysis_run(state, owner_id, &target_rid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Run '{target_rid}' for comparison '{cid}' expired or deleted."
                ))
            })?;
        (found_th, run, false)
    } else {
        // Explicit text vs explicit argument currency contradiction on fresh non-web request
        let pre_text_ccy = pre_parsed
            .presentation_currency
            .as_deref()
            .or_else(|| crate::analysis_nl::extract_currency(prompt).map(|_| ""));
        let _ = pre_text_ccy;
        let fresh_text_ccy = pre_parsed
            .presentation_currency
            .clone()
            .or_else(|| crate::analysis_nl::extract_currency(prompt))
            .map(|c| c.to_ascii_uppercase());
        let fresh_arg_ccy = input
            .reporting_currency
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase());
        if surface != "web" {
            if let (Some(tc), Some(ac)) = (&fresh_text_ccy, &fresh_arg_ccy) {
                if tc != ac {
                    let clar = build_currency_conflict_clarification(tc, ac, prompt, &lang);
                    let mut clar_action = pre_parsed.clone();
                    clar_action.kind = AnalysisActionKind::ClarifyAmbiguity;
                    clar_action.clarification = Some(clar.clone());
                    return Ok(AskAnalysisResponse {
                        analysis_id: String::new(),
                        run_id: String::new(),
                        parent_run_id: None,
                        chart_id: None,
                        comparison_id: None,
                        thread_version: 0,
                        operation_kind: AnalysisOperationKind::ExplainOrVisualize,
                        answer_markdown: clar.question.clone(),
                        clarification: Some(clar),
                        action: clar_action,
                        facts: Vec::new(),
                        assumption_diff: Vec::new(),
                        chart: None,
                        charts: Vec::new(),
                        selection_context: None,
                        fx_snapshot: None,
                        scope_label: input.portfolio_name.clone(),
                        reporting_currency: Some(ac.clone()),
                        input_pin_hash: None,
                        data_complete: None,
                        review: None,
                        comparison: None,
                        preview_id: None,
                        preview_digest: None,
                        predicted_vs_actual: Vec::new(),
                        verification_status: None,
                        verification_summary: None,
                        partial_failures: Vec::new(),
                        original_comparison_id: None,
                        cost_quote: None,
                        actual_cost_usd: 0.0,
                        deep_link_path: "/".to_string(),
                        warnings: Vec::new(),
                        disclaimer: DISCLAIMER_SHORT.to_string(),
                    });
                }
            }
        }
        // Fresh investigation: if scenario is ambiguous or request is unsupported, return BEFORE creating a run!
        if pre_parsed.kind == AnalysisActionKind::ClarifyAmbiguity
            || pre_parsed.kind == AnalysisActionKind::Unsupported
        {
            let answer_md = if pre_parsed.kind == AnalysisActionKind::ClarifyAmbiguity {
                pre_parsed
                    .clarification
                    .as_ref()
                    .map(|c| c.question.clone())
                    .unwrap_or_else(|| pre_parsed.summary.clone())
            } else if lang == "ja" {
                format!("実行不可: {}", pre_parsed.summary)
            } else {
                format!("Unsupported request: {}", pre_parsed.summary)
            };
            return Ok(AskAnalysisResponse {
                analysis_id: String::new(),
                run_id: String::new(),
                parent_run_id: None,
                chart_id: None,
                comparison_id: None,
                thread_version: 0,
                operation_kind: AnalysisOperationKind::ExplainOrVisualize,
                clarification: pre_parsed.clarification.clone(),
                action: pre_parsed,
                answer_markdown: answer_md,
                facts: Vec::new(),
                assumption_diff: Vec::new(),
                chart: None,
                charts: Vec::new(),
                selection_context: None,
                fx_snapshot: None,
                scope_label: input.portfolio_name.clone(),
                reporting_currency: input.reporting_currency.clone(),
                input_pin_hash: None,
                data_complete: None,
                review: None,
                comparison: None,
                preview_id: None,
                preview_digest: None,
                predicted_vs_actual: Vec::new(),
                verification_status: None,
                verification_summary: None,
                partial_failures: Vec::new(),
                original_comparison_id: None,
                cost_quote: None,
                actual_cost_usd: 0.0,
                deep_link_path: "/".to_string(),
                warnings: Vec::new(),
                disclaimer: DISCLAIMER_SHORT.to_string(),
            });
        }
        // Explicit prompt currency wins over workspace fallback default on fresh start
        let ccy = fresh_text_ccy.or(fresh_arg_ccy);
        let origin = Box::pin(create_analysis_run(
            state,
            owner_id,
            CreateAnalysisRunInput {
                analysis_id: None,
                selector: input.selector.clone(),
                portfolio_holdings: input.portfolio_holdings.clone(),
                portfolio_name: input.portfolio_name.clone(),
                portfolio_nav: input.portfolio_nav,
                reporting_currency: ccy,
                as_of_date: input.as_of_date,
                scenario_key: pre_parsed.scenario_key.clone(),
                scenario_text: Some(prompt.to_string()),
                factor_shocks: None,
                locked_factors: Vec::new(),
                analysis_kind: Some(AnalysisKind::Stress),
                branch_label: None,
                language: Some(lang.clone()),
                benchmark: None,
            },
        ))
        .await?;
        let th = state
            .store
            .get_analysis_thread(owner_id, &origin.analysis_id)
            .await
            .map_err(map_store_error)?
            .unwrap();
        (th, origin, true)
    };

    // Multi-tab / stale-version guard
    if let Some(exp) = input.expected_thread_version {
        if thread.version != exp {
            return Err(ApiError::conflict(format!(
                "Analysis thread '{}' changed in another tab or client (expected version {exp}, current {}). Reload to sync.",
                thread.analysis_id, thread.version
            )));
        }
    }

    // Resolve natural-language branch references when `run_id` was NOT explicitly passed
    // AND the user is not asking a comparative "why did this change vs original" question
    // (where "original" designates the baseline rather than replacing the active target!).
    let mut active_run = active_run;
    if eff_run_id.is_none()
        && !pre_parsed.asks_why_changed
        && !pre_parsed.swap_comparison
        && !pre_parsed.expand_other
    {
        if let Some(ref hint) = pre_parsed.target_branch_hint {
            let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
            if let Some(found) = resolve_thread_branch_by_hint(&thread_runs, &active_run, hint) {
                active_run = found;
            }
        }
    }

    let known_tickers: Vec<String> = active_run.holdings_weights.keys().cloned().collect();
    let mut parsed = parse_analysis_prompt(
        prompt,
        &known_tickers,
        eff_selected_id.as_deref(),
        eff_selected_cell,
    );

    // Phase 75: Explicit current-turn currency resolution & contradiction detection.
    // Explicit current-turn choices ALWAYS override stale `thread.active_currency`;
    // genuine disagreement between explicit prompt currency and explicit API `reporting_currency`
    // triggers one concise read-only clarification ($0, 0 new runs).
    let text_ccy = parsed
        .presentation_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase());
    let arg_ccy = input
        .reporting_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase());
    let threshold_ccy = parsed
        .threshold_rules
        .iter()
        .find_map(|r| r.currency.as_deref())
        .map(|s| s.trim().to_ascii_uppercase());
    let mut currency_conflict_clarification: Option<ClarificationPrompt> = None;
    if !bootstrapped_fresh
        && parsed.threshold_rules.is_empty()
        && parsed.threshold_mutation.is_none()
        && input.threshold_mutation.is_none()
    {
        if let (Some(ref tc), Some(ref ac)) = (&text_ccy, &arg_ccy) {
            if tc != ac {
                currency_conflict_clarification =
                    Some(build_currency_conflict_clarification(tc, ac, prompt, &lang));
            }
        }
    }
    let has_any_limit_edit = !parsed.threshold_rules.is_empty()
        || parsed.threshold_mutation.is_some()
        || input.threshold_mutation.is_some();
    let explicit_turn_ccy = if has_any_limit_edit {
        arg_ccy.clone().or_else(|| {
            if parsed.keep_display_currency {
                None
            } else {
                threshold_ccy.clone().or_else(|| text_ccy.clone())
            }
        })
    } else {
        text_ccy.clone().or_else(|| arg_ccy.clone())
    };
    let turn_disp_ccy = explicit_turn_ccy
        .clone()
        .unwrap_or_else(|| thread.active_currency.clone());
    if currency_conflict_clarification.is_some() {
        parsed.kind = AnalysisActionKind::ClarifyAmbiguity;
        parsed.clarification = currency_conflict_clarification.clone();
    } else {
        if input.sizing_request.is_some()
            && parsed.kind != AnalysisActionKind::TestSizeAcrossMarkets
        {
            parsed.kind = AnalysisActionKind::FindFeasibleSize;
            parsed.sizing_request = input.sizing_request.clone();
        } else if input.threshold_mutation.is_some()
            && !matches!(
                parsed.kind,
                AnalysisActionKind::FindFeasibleSize | AnalysisActionKind::TestSizeAcrossMarkets
            )
        {
            parsed.kind = AnalysisActionKind::CompareRuns;
        }
        if let Some(ref c) = explicit_turn_ccy {
            thread.active_currency = c.clone();
        }
    }
    let mut comparison_to_persist: Option<PersistedComparisonView> = None;

    let mut result_run = active_run.clone();
    let mut op_kind = if bootstrapped_fresh {
        AnalysisOperationKind::Origin
    } else {
        AnalysisOperationKind::ExplainOrVisualize
    };
    let mut answer_md = String::new();
    let mut facts: Vec<TraceableFact> = Vec::new();
    let mut assumption_diff: Vec<AssumptionDiffRow> = Vec::new();
    let mut chart_out: Option<AnalysisChartSpec> = None;
    let mut charts_out: Vec<AnalysisChartSpec> = Vec::new();
    let mut review_out: Option<AnalysisReviewRecord> = None;
    let mut comparison_out: Option<Box<AnalysisComparisonResponse>> = None;
    let mut preview_id_out: Option<String> = None;
    let mut preview_digest_out: Option<String> = None;
    let mut predicted_vs_actual_out: Vec<MultiMarketPredictedVsActualRow> = Vec::new();
    let mut verification_status_out: Option<String> = None;
    let mut verification_summary_out: Option<String> = None;
    let mut partial_failures_out: Vec<String> = Vec::new();
    let mut original_comparison_id_out: Option<String> = None;
    let mut clarification_out = parsed.clarification.clone();
    let mut cost_quote_out: Option<AnalysisCostQuote> = None;
    let mut actual_cost_usd = 0.0_f64;
    let mut resolved_selection_ctx: Option<SelectionContext> = input.selection_context.clone();

    match parsed.kind {
        AnalysisActionKind::ExplainAccountInventory => {
            op_kind = AnalysisOperationKind::ExplainOrVisualize;
            // If caller scoped by comparison_id (without explicit run_id) and active_run is a parent
            // without sizing_provenance, prefer the confirmed child run in that comparison!
            let mut inv_run = active_run.clone();
            if input.run_id.is_none() && inv_run.sizing_provenance().is_none() {
                if let Some(ref cid) = eff_comparison_id {
                    if let Ok(cmp_view) = Box::pin(resolve_comparison_view(
                        state,
                        owner_id,
                        ResolveComparisonInput {
                            comparison_id: Some(cid.clone()),
                            reporting_currency: Some(turn_disp_ccy.clone()),
                            language: Some(lang.clone()),
                            persist: false,
                            ..Default::default()
                        },
                    ))
                    .await
                    {
                        for rid in cmp_view.ordered_run_ids.iter().rev() {
                            if let Ok(Some(cand)) = get_cached_analysis_run(state, owner_id, rid).await {
                                if cand.sizing_provenance().is_some() {
                                    inv_run = cand;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let (md, inv_facts) = build_account_inventory_answer(
                &inv_run,
                parsed.position_edit_ticker.as_deref(),
                parsed.position_edit_amount,
                &turn_disp_ccy,
                &lang,
            );
            answer_md = md;
            facts = inv_facts;
            chart_out = inv_run.charts.first().cloned();
            if let Some(ref c) = chart_out {
                charts_out = vec![c.clone()];
            }
        }
        AnalysisActionKind::Unsupported => {
            answer_md = if lang == "ja" {
                format!("実行不可: {}", parsed.summary)
            } else {
                format!("Unsupported request: {}", parsed.summary)
            };
        }
        AnalysisActionKind::ClarifyAmbiguity => {
            answer_md = clarification_out
                .as_ref()
                .map(|c| c.question.clone())
                .unwrap_or_else(|| {
                    "Please clarify the unit before modifying holdings.".to_string()
                });
        }
        AnalysisActionKind::QuoteReviewCost => {
            // Strictly $0 preflight cost quote + deterministic diagnostics — NEVER dispatches paid model call!
            // If user explicitly asks about edited shocks and the current active run has no locks,
            // resolve the edited-shocks case in the active comparison / thread so the right run and its locks are quoted!
            let mut review_target = active_run.clone();
            let lp_q = prompt.to_ascii_lowercase();
            let asks_edited_case = lp_q.contains("edited shock")
                || lp_q.contains("smaller benefit")
                || lp_q.contains("modified shock")
                || lp_q.contains("keep my lock")
                || lp_q.contains("preserve my lock")
                || prompt.contains("変更後の前提")
                || prompt.contains("変更後ショック")
                || prompt.contains("ロックを維持");
            if asks_edited_case && review_target.locked_factors.is_empty() {
                let th_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                if let Some(locked_run) = th_runs
                    .iter()
                    .rev()
                    .find(|r| !r.locked_factors.is_empty())
                {
                    review_target = locked_run.clone();
                }
            }
            let diags = run_deterministic_diagnostics(&review_target);
            let merged_locks = merge_review_locks(&review_target.locked_factors, &parsed.locked_factors);
            let mut ctx = build_redacted_review_context(&review_target, Some(prompt), &diags);
            ctx.locked_factors = merged_locks.clone();
            let quote = estimate_review_cost(
                state.store.as_ref(),
                &state.config,
                &ctx,
                input.allow_search,
            )
            .await;
            cost_quote_out = Some(quote.clone());
            let px_cutoff = review_target
                .effective_pricing_date
                .as_deref()
                .unwrap_or("pinned");
            let fac_cutoff = review_target
                .effective_factor_date
                .as_deref()
                .unwrap_or("pinned");
            let locks_str = if merged_locks.is_empty() {
                if lang == "ja" { "なし".to_string() } else { "None".to_string() }
            } else {
                merged_locks.join(", ")
            };
            answer_md = format_deterministic_diagnostics_markdown(&diags, &quote, &lang);
            if lang == "ja" {
                answer_md.push_str(&format!(
                    "\n- **レビュー対象ケース:** **{}**（`{}`）\n\
                    - **レビュー条件:** 原基準日（価格/為替 `{px_cutoff}` · ファクター `{fac_cutoff}`） · 固定ロック: `{locks_str}` · 検索: `OFF` · 送信範囲: 匿名化ファクター/市場統計のみ（保有銘柄・数量・個人情報なし）\n\
                    *※ 見積もり表示のみ実行しました（有料AI呼び出し 0 回・実費 $0.00）。実行するには明示的に「Ask Gemini」または「Check and rerun」を承認してください。*\n",
                    review_target.branch_label, review_target.run_id
                ));
            } else {
                answer_md.push_str(&format!(
                    "\n- **Selected Case to Challenge:** **{}** (`{}`)\n\
                    - **Review Scope & Guardrails:** Original cutoff (pricing/FX `{px_cutoff}` · factor bar `{fac_cutoff}`) · Preserved locks: `{locks_str}` · Web search: `OFF` · Permitted context: redacted factor shocks & market statistics only (zero holdings, quantities, or PII).\n\
                    *Quote only — zero paid model calls dispatched ($0.00 spend). Confirm 'Ask Gemini' (review-only) or 'Check and rerun' explicitly to authorize spend.*\n",
                    review_target.branch_label, review_target.run_id
                ));
            }
            result_run = review_target.clone();
            chart_out = review_target.charts.first().cloned();
        }
        AnalysisActionKind::SwitchPresentationCurrency => Box::pin(async {
            // Presentation-only switch: NEVER alter holdings, quantities, or shocks!
            let wants_original = parsed.target_run_id.as_deref() == Some("__ORIGINAL__")
                || parsed.target_branch_hint.as_deref() == Some("original");
            let new_ccy = parsed
                .presentation_currency
                .clone()
                .unwrap_or_else(|| turn_disp_ccy.clone());

            // If currently inspecting a comparison (and NOT reverting to original), re-render the
            // ENTIRE persisted comparison set (all run_ids, matrix, ranking, active pair) in the
            // requested display currency without changing any financial inputs!
            let active_cmp_view = if !wants_original {
                input
                    .selection_context
                    .as_ref()
                    .and_then(|sc| sc.comparison_id.as_deref())
                    .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                    .or_else(|| {
                        if input
                            .selection_context
                            .as_ref()
                            .is_some_and(|sc| sc.baseline_run_id.is_some())
                        {
                            thread.comparisons.last()
                        } else {
                            None
                        }
                    })
                    .cloned()
            } else {
                None
            };
            if let Some(prev_view) = active_cmp_view {
                let ids_to_load: Vec<String> = if prev_view.run_ids.len() >= 2 {
                    prev_view.run_ids.clone()
                } else {
                    vec![
                        prev_view.baseline_run_id.clone(),
                        prev_view.target_run_id.clone(),
                    ]
                };
                let mut loaded = Vec::new();
                let mut stale_missing = Vec::new();
                for rid in &ids_to_load {
                    if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                        loaded.push(r);
                    } else {
                        stale_missing.push(rid.clone());
                    }
                }
                if loaded.len() >= 2 {
                    let cmp = compute_comparison_set(
                        &loaded,
                        Some(&prev_view.baseline_run_id),
                        Some(&prev_view.target_run_id),
                        &CompareRequestOptions {
                            display_currency: Some(new_ccy.clone()),
                            top_n: prev_view.top_n,
                            ranking_mode: prev_view
                                .ranking_mode
                                .clone()
                                .unwrap_or_else(|| "abs_delta".to_string()),
                            group_by: if prev_view.active_tab == "factors" {
                                "factor".to_string()
                            } else {
                                "holding".to_string()
                            },
                            factor_method: prev_view
                                .factor_method
                                .clone()
                                .unwrap_or_else(|| "direct".to_string()),
                            expand_other: prev_view.expand_other,
                            swap: false,
                            selected_mark_id: prev_view.selected_mark_id.clone(),
                            existing_comparison_id: Some(prev_view.comparison_id.clone()),
                            comparison_mode: prev_view.comparison_mode.clone(),
                            sort_metric: prev_view.sort_metric.clone(),
                            asks_why_interaction: false,
                            stale_or_missing_run_ids: stale_missing,
                            reference_run_id: prev_view.reference_run_id.clone(),
                            threshold_rules: prev_view.threshold_rules.clone(),
                            settings_version: prev_view.settings_version.max(1),
                            previous_threshold_rules: prev_view.previous_threshold_rules.clone(),
                            previous_settings_version: prev_view.previous_settings_version,
                            lang: lang.clone(),
                            ..Default::default()
                        },
                    )?;
                    // Presentation-only currency switch preserves saved comparison membership intact
                    // without shrinking or overwriting `prev_view.run_ids`.
                    answer_md = cmp.summary_markdown.clone();
                    facts = cmp.facts.clone();
                    let mut out_charts = Vec::new();
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                    thread.active_currency = new_ccy;
                    return Ok::<(), ApiError>(());
                }
            }

            let target_run = if wants_original {
                if let Some(root_id) = thread.run_ids.first() {
                    get_cached_analysis_run(state, owner_id, root_id)
                        .await?
                        .unwrap_or_else(|| active_run.clone())
                } else {
                    active_run.clone()
                }
            } else {
                active_run.clone()
            };
            let ch = build_chart_spec_for_run(
                &target_run,
                AnalysisChartType::PnlWaterfall,
                Some(&new_ccy),
                parsed.top_n,
                Some("holding"),
                None,
                &lang,
                &[],
            );
            let pnl_pct = target_run
                .payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let translated_nav = target_run
                .nav_reporting
                .and_then(|n| translate_run_amount(&target_run, n, &new_ccy));
            let base_ccy = target_run.reporting_currency.clone();
            let is_identity_ccy = base_ccy.eq_ignore_ascii_case(&new_ccy);
            let fx_leg_rate = target_run
                .fx_rates_to_reporting
                .get(&new_ccy)
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0);
            let cross_display_per_base = fx_leg_rate.map(|base_per_new| 1.0 / base_per_new);
            let fx_snap = target_run.fx_snapshot.as_ref();
            let fx_leg_meta = fx_snap.and_then(|s| {
                s.legs
                    .iter()
                    .find(|l| l.base_currency.eq_ignore_ascii_case(&new_ccy))
            });
            let fx_verified = fx_snap.is_some_and(|s| s.verified_market_close);
            let fx_source_str = fx_leg_meta
                .map(|l| l.source.as_str())
                .unwrap_or(if fx_verified {
                    "market_daily_close"
                } else {
                    "unverified_legacy_fx"
                });
            let fx_date_str = fx_leg_meta
                .and_then(|l| l.observation_date.as_deref())
                .or(target_run.effective_fx_date.as_deref())
                .unwrap_or("—");
            let fx_snap_id = fx_snap.map(|s| s.snapshot_id.as_str()).unwrap_or("legacy");

            let (nav_str, pnl_str) = match translated_nav {
                Some((n_tr, c_eff, _)) => (
                    format_money(n_tr, &c_eff),
                    format_signed_money(pnl_pct * n_tr, &c_eff),
                ),
                None => (
                    if lang == "ja" {
                        format!("NAV 換算不可（{new_ccy} レート欠損）")
                    } else {
                        format!("NAV unavailable (missing verified {new_ccy} FX leg)")
                    },
                    "—".to_string(),
                ),
            };
            let fx_formula_str = if is_identity_ccy {
                if lang == "ja" {
                    format!("元の表示通貨（{new_ccy}）と同一のため為替換算なし（NAV = {nav_str}）")
                } else {
                    format!("Native run reporting currency ({new_ccy}); no FX conversion required (NAV = {nav_str})")
                }
            } else {
                match (target_run.nav_reporting, cross_display_per_base) {
                    (Some(n_base), Some(cross)) => format!(
                        "{} × {:.6} {new_ccy}/{base_ccy} = {nav_str}",
                        format_money(n_base, &base_ccy),
                        cross
                    ),
                    _ => format!("NAV_{new_ccy} = NAV_{base_ccy} / FX({base_ccy} per 1 {new_ccy})"),
                }
            };

            if lang == "ja" {
                answer_md = format!(
                    "元のケース **{}**（`{}`）を、保有株数・ファクターショックを一切変更せずに **{new_ccy}建て** で再表示しました。\n\n\
                    - **表示基準NAV:** {nav_str} · **シナリオ損益:** **{:+.2}%**（{pnl_str}）\n\
                    - **為替レート出所・計算式:** `{fx_source_str}`（観測日 `{fx_date_str}` · スナップショット `{fx_snap_id}` · 市場終値検証: `{fx_verified}`）\n  `{fx_formula_str}`\n\
                    - **変更なし:** 保有株数・ファクターショック・基準日（`{}`）はすべて固定のままです。\n",
                    target_run.branch_label,
                    target_run.run_id,
                    pnl_pct * 100.0,
                    target_run.effective_pricing_date.as_deref().unwrap_or("—"),
                );
                if !fx_verified {
                    answer_md.push_str(
                        "- **注意（レガシーFX）:** この保存済みランは検証済み日付FXメタデータを持たないため、最新の検証済み終値で再計算した新規分岐の作成を推奨します。\n",
                    );
                }
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(&format!(
                        "\n### 為替換算（FX Translation）と為替ショック（FX Shock）の違い\n\
                        1. **為替換算（表示通貨の切替）:** 同じポートフォリオ評価額と損益率（{:+.2}%）を、基準日（`{fx_date_str}`）の固定為替レート（`{fx_source_str}`）で **{new_ccy}** に換算して表示する**表示上の単位変換**です。保有株数・リスク特性・損益率（%）は一切変わりません。\n\
                        2. **為替ショック（シナリオ内の USDJPY 変動）:** シナリオ内で `USDJPY` ファクター自体が変動したときに、各銘柄の対数為替ベータ（β）や外貨建て資産を通じて**ポートフォリオの経済的損益率（%）そのものが変化するストレス要因**です。\n",
                        pnl_pct * 100.0
                    ));
                }
            } else {
                answer_md = format!(
                    "Switched presentation of **{}** (`{}`) to **{new_ccy}** without modifying any holdings, share quantities, or scenario shocks.\n\n\
                    - **Translated NAV:** {nav_str} · **Scenario P&L:** **{:+.2}%** ({pnl_str})\n\
                    - **FX Provenance & Formula:** `{fx_source_str}` (observation date `{fx_date_str}` · snapshot `{fx_snap_id}` · verified close: `{fx_verified}`)\n  `{fx_formula_str}`\n",
                    target_run.branch_label,
                    target_run.run_id,
                    pnl_pct * 100.0,
                );
                if !fx_verified {
                    answer_md.push_str(
                        "- **Legacy FX Notice:** This stored run lacks verified dated FX provenance; original evidence is preserved, and you may explicitly create a refreshed branch to compute verified closes.\n",
                    );
                }
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(&format!(
                        "\n### FX Translation vs. Modeled FX Shock\n\
                        1. **FX Translation (presentation-only):** Converts the same pinned NAV and percentage return ({:+.2}%) into **{new_ccy}** using the pinned `{fx_date_str}` close (`{fx_source_str}`). Holdings, weights, and percentage P&L do NOT change.\n\
                        2. **Modeled FX Shock (economic stress):** Shocks the `USDJPY` log-return factor inside the scenario, changing percentage portfolio P&L through each holding's FX sensitivity and factor betas.\n",
                        pnl_pct * 100.0
                    ));
                }
            }
            facts.push(TraceableFact {
                label: if is_identity_ccy {
                    format!("Native currency display ({new_ccy}, no FX conversion)")
                } else {
                    format!("Presentation-only currency translation ({base_ccy} -> {new_ccy})")
                },
                value_display: format!("{:+.2}% ({pnl_str})", pnl_pct * 100.0),
                run_id: target_run.run_id.clone(),
                metric: "presentation_currency_translation".to_string(),
                formula: fx_formula_str,
                denominator: Some(nav_str),
                sign_convention: "Negative = loss; percentage return invariant under translation"
                    .to_string(),
                currency: new_ccy.clone(),
                horizon: target_run.horizon_label.clone(),
                exclusions: if !fx_verified {
                    vec!["unverified_legacy_fx".to_string()]
                } else {
                    Vec::new()
                },
                rows: vec![TraceableCalculationRow {
                    item: if is_identity_ccy {
                        format!("{new_ccy} (native)")
                    } else {
                        format!("{base_ccy}/{new_ccy} FX Leg")
                    },
                    value: if is_identity_ccy {
                        1.0
                    } else {
                        cross_display_per_base.unwrap_or(0.0)
                    },
                    display: if is_identity_ccy {
                        format!("Native {new_ccy} (no conversion)")
                    } else {
                        cross_display_per_base
                            .map(|r| format!("{r:.6} {new_ccy} per 1 {base_ccy}"))
                            .unwrap_or_else(|| "missing".to_string())
                    },
                    detail: format!(
                        "source={fx_source_str}, date={fx_date_str}, snapshot={fx_snap_id}, verified={fx_verified}"
                    ),
                }],
            });
            thread.active_currency = new_ccy;
            result_run = target_run;
            chart_out = Some(ch);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::UndoLastEdit => {
            let steps = parsed.target_history_steps_back.unwrap_or(1).max(1);
            let mut cursor_run = active_run.clone();
            let mut moved = 0_usize;
            for _ in 0..steps {
                if let Some(ref pid) = cursor_run.parent_run_id {
                    if let Some(parent) = get_cached_analysis_run(state, owner_id, pid).await? {
                        cursor_run = parent;
                        moved += 1;
                        continue;
                    }
                }
                // Fallback to chronological position in thread.run_ids
                if let Some(pos) = thread.run_ids.iter().position(|id| id == &cursor_run.run_id) {
                    if pos > 0 {
                        if let Some(prev) =
                            get_cached_analysis_run(state, owner_id, &thread.run_ids[pos - 1])
                                .await?
                        {
                            cursor_run = prev;
                            moved += 1;
                            continue;
                        }
                    }
                }
                break;
            }
            if moved > 0 {
                result_run = cursor_run.clone();
                let ch = build_chart_spec_for_run(
                    &cursor_run,
                    AnalysisChartType::PnlWaterfall,
                    Some(&thread.active_currency),
                    None,
                    Some("holding"),
                    None,
                    &lang,
                    &[],
                );
                chart_out = Some(ch);
                answer_md = if lang == "ja" {
                    format!(
                        "{moved}ステップ前のラン **{}**（`{}`）へ戻しました（分岐履歴は不変のまま保持されています）。",
                        cursor_run.branch_label, cursor_run.run_id
                    )
                } else {
                    format!(
                        "Navigated back {moved} step(s) to **{}** (`{}`). All immutable branches remain preserved.",
                        cursor_run.branch_label, cursor_run.run_id
                    )
                };
            } else {
                answer_md = if lang == "ja" {
                    "現在のランは元のルートランのため、これ以上戻せる親ランがありません。"
                        .to_string()
                } else {
                    "This run is already the original root run; there is no earlier parent edit to undo.".to_string()
                };
            }
        }
        AnalysisActionKind::SwitchChartView => {
            let disp_ccy = parsed
                .presentation_currency
                .as_deref()
                .or(input.reporting_currency.as_deref())
                .unwrap_or(&thread.active_currency)
                .to_string();
            let requested_types = if !parsed.target_chart_types.is_empty() {
                parsed.target_chart_types.clone()
            } else {
                vec![parsed
                    .target_chart_type
                    .unwrap_or(AnalysisChartType::PnlWaterfall)]
            };
            let mut built_charts: Vec<AnalysisChartSpec> = Vec::with_capacity(requested_types.len());
            for ctype in &requested_types {
                let cmp_runs = if *ctype == AnalysisChartType::ScenarioComparison {
                    load_thread_runs(state, owner_id, &thread.run_ids)
                        .await
                        .into_iter()
                        .filter(|r| r.analysis_kind == AnalysisKind::Stress)
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                built_charts.push(build_chart_spec_for_run(
                    &active_run,
                    *ctype,
                    Some(&disp_ccy),
                    parsed.top_n,
                    Some("holding"),
                    eff_selected_id.as_deref(),
                    &lang,
                    &cmp_runs,
                ));
            }
            let titles: Vec<String> = built_charts
                .iter()
                .map(|c| format!("**{}** (`{}`)", c.title, c.chart_id))
                .collect();
            let pnl_pct = active_run
                .payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64);
            let pnl_note = pnl_pct
                .map(|p| {
                    let m = active_run
                        .nav_reporting
                        .and_then(|n| translate_run_amount(&active_run, n, &disp_ccy))
                        .map(|(n_tr, c, _)| format!(" ({})", format_signed_money(p * n_tr, &c)))
                        .unwrap_or_default();
                    format!(" · Scenario P&L **{:+.2}%**{m}", p * 100.0)
                })
                .unwrap_or_default();
            answer_md = if lang == "ja" {
                format!(
                    "固定ラン `{}`（{}）から {} を生成しました（$0・再計算なし）{}。",
                    active_run.run_id,
                    active_run.branch_label,
                    titles.join(" / "),
                    pnl_note
                )
            } else {
                format!(
                    "Rendered {} on pinned run `{}` ({}, $0, single calculation){}.",
                    titles.join(" and "),
                    active_run.run_id,
                    active_run.branch_label,
                    pnl_note
                )
            };
            chart_out = built_charts.first().cloned();
            charts_out = built_charts;
        }
        AnalysisActionKind::BranchFromCell => {
            op_kind = AnalysisOperationKind::Branch;
            let hm_opt = active_run
                .charts
                .iter()
                .find_map(|c| c.heatmap.as_ref());
            let Some(hm) = hm_opt else {
                return Err(ApiError::bad_request(
                    "Active run does not contain a sensitivity heatmap; select a heatmap run and cell first.",
                ));
            };
            let Some((ri, ci)) = parsed.selected_cell else {
                return Err(ApiError::bad_request(
                    "Select a valid heatmap cell (row_idx, col_idx) before branching.",
                ));
            };
            // Allow prompt to explicitly confirm scoped lock override (e.g. "override lock USDJPY")
            let mut unlocks = input.scoped_unlock_factors.clone();
            let lower_p = prompt.to_ascii_lowercase();
            if lower_p.contains("override lock")
                || lower_p.contains("unlock ")
                || prompt.contains("ロックを解除")
                || prompt.contains("ロック上書き")
            {
                for fac in [&hm.x_factor, &hm.y_factor] {
                    if lower_p.contains(&fac.to_ascii_lowercase()) || lower_p.contains("all") {
                        unlocks.push(fac.clone());
                    }
                }
            }
            match Box::pin(branch_from_heatmap_cell(
                state,
                owner_id,
                &active_run,
                ri,
                ci,
                &unlocks,
                input.request_id.as_deref(),
                &lang,
            ))
            .await?
            {
                BranchCellOutcome::Branched {
                    child,
                    diff,
                    idempotent_hit,
                } => {
                    let child = *child;
                    assumption_diff = diff;
                    result_run = child.clone();
                    let cmp = compare_analysis_runs_impl(
                        &[active_run.clone(), child.clone()],
                        Some(&turn_disp_ccy),
                        &lang,
                    )?;
                    if let Some(ref pv) = cmp.persisted_view {
                        upsert_thread_comparison(&mut thread, pv.clone());
                    }
                    answer_md = if lang == "ja" {
                        format!(
                            "選択セル ({ri}, {ci}) から不変の子分岐 **{}**（`{}`）を{}しました。\n\n{}",
                            child.branch_label,
                            child.run_id,
                            if idempotent_hit {
                                "重複リクエスト検出により既存返却"
                            } else {
                                "作成"
                            },
                            cmp.summary_markdown
                        )
                    } else {
                        format!(
                            "{} child branch **{}** (`{}`) from selected cell ({ri}, {ci}) preserving all other parent assumptions and locks.\n\n{}",
                            if idempotent_hit {
                                "Returned existing idempotent"
                            } else {
                                "Created single immutable"
                            },
                            child.branch_label,
                            child.run_id,
                            cmp.summary_markdown
                        )
                    };
                    facts = cmp.facts.clone();
                    chart_out = child.charts.first().cloned().or(Some(cmp.chart.clone()));
                    comparison_out = Some(Box::new(cmp));
                }
                BranchCellOutcome::LockedAxes { locked_axes, cell } => {
                    op_kind = AnalysisOperationKind::ExplainOrVisualize;
                    let locked_list = locked_axes.join(", ");
                    let q = if lang == "ja" {
                        format!(
                            "セル ({ri}, {ci})（{} = {}, {} = {}）への分岐には、親ランでロック中の軸（{locked_list}）に対する明示的なスコープ付き解除が必要です。親ロックを維持したままこのセルだけ上書きして分岐しますか？",
                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                        )
                    } else {
                        format!(
                            "Branching from cell ({ri}, {ci}) ({} = {}, {} = {}) changes parent-locked axis `{locked_list}`. Confirm an explicit scoped override for `{locked_list}` (parent locks remain preserved on the child)?",
                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                        )
                    };
                    clarification_out = Some(ClarificationPrompt {
                        question: q.clone(),
                        options: vec![ClarificationOption {
                            id: format!("scoped_override_{ri}_{ci}"),
                            label: if lang == "ja" {
                                format!("{locked_list} のみスコープ解除してセル ({ri}, {ci}) から分岐")
                            } else {
                                format!("Branch from cell ({ri}, {ci}) with scoped override for {locked_list}")
                            },
                            description: format!(
                                "Applies {} = {} and {} = {}; keeps all other shocks and locks intact.",
                                cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                            ),
                            follow_up_prompt: format!(
                                "Branch from cell ({ri}, {ci}) and override lock {locked_list}"
                            ),
                        }],
                    });
                    answer_md = q;
                    chart_out = active_run.charts.first().cloned();
                }
            }
        }
        AnalysisActionKind::EditPositionHypothetical => Box::pin(async {
            // Respect explicit baseline reference (e.g. "Use the same original AI capex unwind")
            let base_run = if parsed.target_branch_hint.as_deref() == Some("original") {
                if let Some(root_id) = thread.run_ids.first() {
                    get_cached_analysis_run(state, owner_id, root_id)
                        .await?
                        .unwrap_or_else(|| active_run.clone())
                } else {
                    active_run.clone()
                }
            } else {
                active_run.clone()
            };
            let tk = parsed
                .position_edit_ticker
                .clone()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let unit = parsed
                .position_edit_unit
                .clone()
                .unwrap_or_else(|| "position_pct".to_string());
            let amt = parsed.position_edit_amount.unwrap_or(0.0);
            let is_weights_only = base_run.holdings_basis == "hypothetical_weights"
                || base_run.resolved_positions.is_empty();

            // Fail closed BEFORE creating a branch if non-USD proceeds cash cannot be honestly
            // modeled with currency-specific FX sensitivity inside an inline weights stress run.
            if let Some(ref req_cash_ccy) = parsed.proceeds_cash_currency {
                if !req_cash_ccy.eq_ignore_ascii_case("USD") {
                    op_kind = AnalysisOperationKind::ExplainOrVisualize;
                    let q = if lang == "ja" {
                        format!(
                            "ウェイト基準のストレス試算エンジンは USD ニューメレール（`{CASH_USD_TICKER}`: USD建て0%ファクターショック）のみを厳密に表現でき、**{req_cash_ccy} 建て現金**を単純なゼロリターン現金に黙って置き換えることはしません（為替変動による経済的損益が欠落するため）。次のいずれかを選択してください（分岐未作成・変更なし）:"
                        )
                    } else {
                        format!(
                            "The inline weights stress engine models USD-numeraire cash (`{CASH_USD_TICKER}`, 0% modeled return in USD before pinned-FX display translation) and will NOT silently replace explicitly requested **{req_cash_ccy} cash** with a zero-return placeholder because `{req_cash_ccy}` cash carries real FX exposure. Zero branches were created. Choose a supported option:"
                        )
                    };
                    clarification_out = Some(ClarificationPrompt {
                        question: q.clone(),
                        options: vec![
                            ClarificationOption {
                                id: "proceeds_cash_usd".to_string(),
                                label: if lang == "ja" {
                                    format!("売却代金を USD 現金（{CASH_USD_TICKER}）として仮説実行")
                                } else {
                                    format!("Hold proceeds as USD cash ({CASH_USD_TICKER}) and run hypothetical")
                                },
                                description: format!(
                                    "Preserves explicit USD denomination ({CASH_USD_TICKER}) with 0% USD factor shock."
                                ),
                                follow_up_prompt: format!(
                                    "Reduce {tk} by {amt}% of the current holding and keep the proceeds as USD cash. Use the same original scenario. Run this as a hypothetical only."
                                ),
                            },
                            ClarificationOption {
                                id: "cancel_no_branch".to_string(),
                                label: if lang == "ja" {
                                    "分岐を作成せずに現在の結果を維持".to_string()
                                } else {
                                    "Keep current run unchanged (no hypothetical branch)".to_string()
                                },
                                description: "No branch created; explore FX shock sensitivity separately.".to_string(),
                                follow_up_prompt: "Explain this result without changing assumptions".to_string(),
                            },
                        ],
                    });
                    answer_md = q;
                    chart_out = base_run.charts.first().cloned();
                    return Ok::<(), ApiError>(());
                }
            }

            if unit == "shares" && is_weights_only {
                // NEVER fabricate share counts when only weights are known!
                op_kind = AnalysisOperationKind::ExplainOrVisualize;
                let cash_clause = parsed
                    .proceeds_cash_currency
                    .as_deref()
                    .map(|c| format!(" and keep the proceeds as {c} cash"))
                    .unwrap_or_default();
                answer_md = if lang == "ja" {
                    format!(
                        "現在のラン（`{}`）は構成比（ウェイト）ベースのため、`{tk}` の実保有株数が存在せず、{amt} 株の売却数量を捏造できません。代わりに保有分の%削減、またはポートフォリオウェイトのポイント調整を指定してください。",
                        base_run.run_id
                    )
                } else {
                    format!(
                        "Cannot sell {amt} shares of `{tk}` on run `{}` because only portfolio weights are known (`holdings_basis = {}`); Nami never fabricates share counts. Choose a percentage reduction of the position or a percentage-point weight shift instead.",
                        base_run.run_id, base_run.holdings_basis
                    )
                };
                clarification_out = Some(ClarificationPrompt {
                    question: answer_md.clone(),
                    options: vec![
                        ClarificationOption {
                            id: "position_pct".to_string(),
                            label: format!("Trim {tk} by {amt}% of current holding"),
                            description: "Proportional hypothetical weight reduction.".to_string(),
                            follow_up_prompt: format!("Reduce {tk} by {amt}% of the current holding{cash_clause} as a hypothetical only"),
                        },
                        ClarificationOption {
                            id: "weight_pp".to_string(),
                            label: format!("Reduce {tk} weight by {amt} percentage points"),
                            description: "Direct weight shift with residual allocated to cash.".to_string(),
                            follow_up_prompt: format!("Reduce {tk} portfolio weight by {amt} percentage points{cash_clause} as a hypothetical only"),
                        },
                    ],
                });
                chart_out = base_run.charts.first().cloned();
            } else {
                op_kind = AnalysisOperationKind::Branch;
                let mut next_weights = base_run.holdings_weights.clone();
                let before_w = next_weights.get(&tk).copied().unwrap_or(0.0);
                if before_w <= 0.0 {
                    return Err(ApiError::bad_request(format!(
                        "Holding '{tk}' is not present in run '{}'.",
                        base_run.run_id
                    )));
                }
                let after_w = match unit.as_str() {
                    "weight_pp" => (before_w - amt / 100.0).max(0.0),
                    "position_pct" => (before_w * (1.0 - (amt / 100.0).clamp(0.0, 1.0))).max(0.0),
                    "shares" => {
                        let mut total_shares = 0.0_f64;
                        let mut total_unlocked = 0.0_f64;
                        for p in base_run
                            .resolved_positions
                            .iter()
                            .filter(|p| p.ticker.eq_ignore_ascii_case(&tk))
                        {
                            let q = p.quantity.abs();
                            let locked = parse_note_f64_service(&p.notes, "locked_shares=")
                                .unwrap_or(0.0)
                                .clamp(0.0, q);
                            total_shares += q;
                            total_unlocked += (q - locked).max(0.0);
                        }
                        if total_shares <= 0.0 {
                            return Err(ApiError::bad_request(format!(
                                "No recorded share quantity for '{tk}' to subtract {amt} shares."
                            )));
                        }
                        if amt > total_unlocked + 1e-9 {
                            return Err(ApiError::unprocessable(format!(
                                "Cannot trim {amt:.0} shares of '{tk}': only {total_unlocked:.0} unlocked share(s) remain out of {total_shares:.0} total shares (respecting account locks)."
                            )));
                        }
                        let frac = (amt / total_shares).clamp(0.0, 1.0);
                        (before_w * (1.0 - frac)).max(0.0)
                    }
                    _ => before_w,
                };
                let freed = (before_w - after_w).max(0.0);
                if after_w <= 1e-6 {
                    next_weights.shift_remove(&tk);
                } else {
                    next_weights.insert(tk.clone(), after_w);
                }
                let cash_key = if parsed
                    .proceeds_cash_currency
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("USD"))
                    || base_run.holdings_weights.contains_key(CASH_USD_TICKER)
                {
                    CASH_USD_TICKER
                } else {
                    "CASH"
                };
                if freed > 1e-6 {
                    *next_weights.entry(cash_key.to_string()).or_insert(0.0) += freed;
                }
                let pf = Portfolio::new(
                    &base_run.run_id,
                    &base_run.scope_label,
                    next_weights.clone(),
                    base_run.benchmark_ticker.clone(),
                )
                .map_err(map_free_engine_error)?;
                let pinned_date = base_run
                    .requested_as_of_date
                    .as_deref()
                    .or(base_run.effective_pricing_date.as_deref())
                    .or(base_run.effective_factor_date.as_deref())
                    .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
                let outcome = Box::pin(evaluate_shocks_for_portfolio(
                    &state.deps,
                    &pf,
                    &base_run.factor_shocks,
                    None,
                    false,
                    4.0,
                    pinned_date,
                ))
                .await
                .map_err(map_free_engine_error)?;

                let usd_cash_note = if cash_key == CASH_USD_TICKER {
                    format!(
                        "Proceeds held explicitly in USD cash (`{CASH_USD_TICKER}`, {:.2}% weight): 0.00% modeled factor return in USD numeraire, translated to {turn_disp_ccy} at pinned dated FX.",
                        freed * 100.0
                    )
                } else {
                    format!(
                        "Proceeds held in `{cash_key}` ({:.2}% weight, 0.00% USD-numeraire shock).",
                        freed * 100.0
                    )
                };
                let diff_row = AssumptionDiffRow {
                    key: tk.clone(),
                    label: format!("{tk} weight (hypothetical)"),
                    unit: "weight".to_string(),
                    before: Some(before_w),
                    after: Some(after_w),
                    delta: Some(after_w - before_w),
                    before_display: format!("{:.2}%", before_w * 100.0),
                    after_display: format!("{:.2}% (+{:.2}% {cash_key})", after_w * 100.0, freed * 100.0),
                    locked: false,
                    source: format!("hypothetical_position_edit:{unit}"),
                };
                let cash_diff_row = AssumptionDiffRow {
                    key: cash_key.to_string(),
                    label: if cash_key == CASH_USD_TICKER {
                        "USD Cash Proceeds (explicit USD denomination)".to_string()
                    } else {
                        "Cash Proceeds".to_string()
                    },
                    unit: "weight".to_string(),
                    before: Some(base_run.holdings_weights.get(cash_key).copied().unwrap_or(0.0)),
                    after: Some(next_weights.get(cash_key).copied().unwrap_or(0.0)),
                    delta: Some(freed),
                    before_display: format!(
                        "{:.2}%",
                        base_run.holdings_weights.get(cash_key).copied().unwrap_or(0.0) * 100.0
                    ),
                    after_display: format!(
                        "{:.2}% ({})",
                        next_weights.get(cash_key).copied().unwrap_or(0.0) * 100.0,
                        if cash_key == CASH_USD_TICKER { "USD cash, 0% USD factor shock" } else { "cash" }
                    ),
                    locked: false,
                    source: "hypothetical_cash_proceeds".to_string(),
                };
                let run_id = make_opaque_id("anrun", &format!("{}:pos:{tk}:{cash_key}", base_run.run_id));
                let mut next_payload = base_run.payload.clone();
                if let Some(obj) = next_payload.as_object_mut() {
                    obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
                    obj.insert("ticker_betas_rel".to_string(), json!(outcome.ticker_betas_rel));
                }
                let mut child = AnalysisRunRecord {
                    run_id,
                    analysis_id: base_run.analysis_id.clone(),
                    parent_run_id: Some(base_run.run_id.clone()),
                    owner_id: owner_id.to_string(),
                    branch_label: format!("Hypothetical Trim {tk} (-{amt} {unit} → {cash_key})"),
                    operation_kind: AnalysisOperationKind::Branch,
                    analysis_kind: AnalysisKind::WhatIf,
                    scope_label: base_run.scope_label.clone(),
                    selector: base_run.selector.clone(),
                    resolved_positions: base_run.resolved_positions.clone(),
                    holdings_weights: next_weights.clone(),
                    holdings_basis: "hypothetical_what_if".to_string(),
                    nav_reporting: base_run.nav_reporting,
                    reporting_currency: base_run.reporting_currency.clone(),
                    fx_rates_to_reporting: base_run.fx_rates_to_reporting.clone(),
                    fx_snapshot: base_run.fx_snapshot.clone(),
                    request_id: input.request_id.clone(),
                    request_fingerprint: None,
                    data_complete: base_run.data_complete,
                    excluded_balance_count: base_run.excluded_balance_count,
                    requested_as_of_date: base_run.requested_as_of_date.clone(),
                    effective_pricing_date: base_run.effective_pricing_date.clone(),
                    effective_fx_date: base_run.effective_fx_date.clone(),
                    effective_factor_date: Some(outcome.factor_date.clone()),
                    effective_factor_observation_end: Some(outcome.factor_date.clone()),
                    completion_enabled: Some(false),
                    horizon_label: base_run.horizon_label.clone(),
                    benchmark_ticker: base_run.benchmark_ticker.clone(),
                    factor_shocks: base_run.factor_shocks.clone(),
                    factor_units: base_run.factor_units.clone(),
                    locked_factors: base_run.locked_factors.clone(),
                    assumptions_summary: vec![
                        format!(
                            "Hypothetical holding trim from {} ({}): {tk} {:.2}% -> {:.2}% (no real portfolio modified)",
                            base_run.branch_label,
                            base_run.run_id,
                            before_w * 100.0,
                            after_w * 100.0
                        ),
                        usd_cash_note.clone(),
                    ],
                    assumption_diff: vec![diff_row.clone(), cash_diff_row.clone()],
                    model_version: NAMI_ENGINE_VERSION.to_string(),
                    seed: None,
                    sampler_version: None,
                    seed_exact: true,
                    cache_key: None,
                    input_pin_hash: compute_input_pin_hash(
                        &next_weights,
                        &base_run.factor_shocks,
                        base_run.effective_pricing_date.as_deref(),
                        Some(&outcome.factor_date),
                        &base_run.reporting_currency,
                        AnalysisKind::WhatIf,
                    ),
                    run_manifest: base_run.run_manifest.clone(),
                    coverage: base_run.coverage.clone(),
                    warnings: base_run.warnings.clone(),
                    payload: next_payload,
                    default_chart_id: None,
                    charts: Vec::new(),
                    reviews: Vec::new(),
                    created_at: Utc::now(),
                    expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
                };
                let cmp = compute_ordered_comparison(
                    &base_run,
                    &child,
                    &[],
                    &CompareRequestOptions {
                        display_currency: Some(turn_disp_ccy.clone()),
                        lang: lang.clone(),
                        ..Default::default()
                    },
                )?;
                let wf = build_chart_spec_for_run(
                    &child,
                    AnalysisChartType::PnlWaterfall,
                    Some(&turn_disp_ccy),
                    Some(8),
                    Some("holding"),
                    None,
                    &lang,
                    &[],
                );
                let primary_chart = cmp.holdings_chart.clone().unwrap_or_else(|| cmp.chart.clone());
                child.default_chart_id = Some(primary_chart.chart_id.clone());
                child.charts = vec![primary_chart.clone(), wf];
                save_and_cache_run(state, &child).await?;
                if let Some(ref pv) = cmp.persisted_view {
                    upsert_thread_comparison(&mut thread, pv.clone());
                }
                assumption_diff = vec![diff_row, cash_diff_row];
                result_run = child;
                answer_md = if lang == "ja" {
                    format!(
                        "元のケース（`{}`）のショック・基準日を固定したまま、`{tk}` を {:.2}% → {:.2}% へ削減する**仮説分岐のみ**を作成しました（実ポートフォリオ変更なし）。\n- **現金扱い:** {usd_cash_note}\n\n{}",
                        base_run.run_id,
                        before_w * 100.0,
                        after_w * 100.0,
                        cmp.summary_markdown
                    )
                } else {
                    format!(
                        "Created non-destructive **hypothetical-only** branch from `{}` trimming `{tk}` ({:.2}% → {:.2}%, zero real portfolio edits).\n- **Cash Valuation & Scenario Treatment:** {usd_cash_note}\n\n{}",
                        base_run.run_id,
                        before_w * 100.0,
                        after_w * 100.0,
                        cmp.summary_markdown
                    )
                };
                facts = cmp.facts.clone();
                let mut out_charts = vec![primary_chart.clone()];
                if let Some(ref fc) = cmp.factors_chart {
                    out_charts.push(fc.clone());
                }
                chart_out = Some(primary_chart);
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ExplainSelection
        | AnalysisActionKind::ExplainResult
        | AnalysisActionKind::ExplainChange => Box::pin(async {
            // STRICTLY READ-ONLY: zero new runs, zero pricing jobs, zero financial edits, $0 cost!
            let disp_ccy = turn_disp_ccy.clone();
            let lower_p = prompt.to_ascii_lowercase();
            let has_cmp_selection = input
                .selection_context
                .as_ref()
                .is_some_and(|sc| sc.comparison_id.is_some() || sc.baseline_run_id.is_some());
            let asks_why_changed = parsed.asks_why_changed
                || parsed.kind == AnalysisActionKind::ExplainChange
                || has_cmp_selection;

            // 1. Validate stale chart_id in selection_context if supplied (allow comparison charts too!)
            if let Some(ref sc) = input.selection_context {
                if let Some(ref sc_cid) = sc.chart_id {
                    let known_cid = active_run.charts.iter().any(|c| &c.chart_id == sc_cid)
                        || thread.active_chart_id.as_deref() == Some(sc_cid.as_str())
                        || sc_cid.contains("cmp_")
                        || sc.comparison_id.as_ref().is_some_and(|cid| {
                            thread.comparisons.iter().any(|c| &c.comparison_id == cid)
                        });
                    if !known_cid
                        && !active_run.charts.is_empty()
                        && parsed.selected_cell.is_none()
                        && !asks_why_changed
                    {
                        answer_md = if lang == "ja" {
                            format!(
                                "選択されたチャート参照（`{sc_cid}`）は現在のラン（`{}`）では最新ではありません。チャート上の有効なセルまたはバーを再選択してください（$0・変更なし）。",
                                active_run.run_id
                            )
                        } else {
                            format!(
                                "The referenced chart selection (`{sc_cid}`) is stale for active run `{}`. Please select a valid mark on the current chart ($0, no state changed).",
                                active_run.run_id
                            )
                        };
                        chart_out = active_run.charts.first().cloned();
                    }
                }
            }

            // 2. Heatmap cell explanation (from stored grid ONLY — zero recomputation!)
            if answer_md.is_empty()
                && !asks_why_changed
                && (active_run.analysis_kind == AnalysisKind::SensitivityHeatmap
                    || parsed.selected_cell.is_some()
                    || lower_p.contains("worst cell")
                    || lower_p.contains("heatmap cell")
                    || lower_p.contains("this cell")
                    || prompt.contains("最悪セル")
                    || prompt.contains("このセル"))
            {
                if let Some(hm_chart) = active_run
                    .charts
                    .iter()
                    .find(|c| c.chart_type == AnalysisChartType::SensitivityHeatmap)
                {
                    if let Some(ref hm) = hm_chart.heatmap {
                        let req_rc = parsed.selected_cell.or_else(|| {
                            if lower_p.contains("worst") || prompt.contains("最悪") {
                                Some(hm.worst_cell)
                            } else {
                                None
                            }
                        });
                        match req_rc {
                            None => {
                                answer_md = if lang == "ja" {
                                    format!(
                                        "説明するセルが選択されていません。{}×{} グリッド上のセル（例: 行 1, 列 4）を選択してから再度「Explain」を押してください。",
                                        hm.y_steps_label.len(),
                                        hm.x_steps_label.len()
                                    )
                                } else {
                                    format!(
                                        "No heatmap cell is currently selected. Select a valid cell on the {}×{} grid (e.g. row 1, col 4) and try again.",
                                        hm.y_steps_label.len(),
                                        hm.x_steps_label.len()
                                    )
                                };
                                chart_out = Some(hm_chart.clone());
                            }
                            Some((ri, ci)) => {
                                if let Some(cell) =
                                    hm.cells.iter().find(|c| c.row_idx == ri && c.col_idx == ci)
                                {
                                    let nav_c = active_run
                                        .nav_reporting
                                        .and_then(|n| translate_run_amount(&active_run, n, &disp_ccy))
                                        .map(|(v, _, _)| v);
                                    let cell_money_val = nav_c.map(|n| cell.pnl_pct * n);
                                    let rep = cell_money_val
                                        .map(|v| format!(" ({})", format_signed_money(v, &disp_ccy)))
                                        .unwrap_or_default();

                                    let mut sorted_drivers: Vec<(&String, f64)> = cell
                                        .holding_impacts_pct
                                        .iter()
                                        .map(|(k, &v)| (k, v))
                                        .collect();
                                    sorted_drivers
                                        .sort_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));

                                    let mut driver_rows: Vec<TraceableCalculationRow> = Vec::new();
                                    let mut driver_lines = String::new();
                                    if !sorted_drivers.is_empty() {
                                        for (tk, imp) in sorted_drivers.iter().take(8) {
                                            let dm = nav_c
                                                .map(|n| {
                                                    format!(" ({})", format_signed_money(imp * n, &disp_ccy))
                                                })
                                                .unwrap_or_default();
                                            let share = if cell.pnl_pct.abs() > 1e-9 {
                                                (*imp / cell.pnl_pct) * 100.0
                                            } else {
                                                0.0
                                            };
                                            driver_lines.push_str(&format!(
                                                "- `{tk}`: **{:+.2} pp**{dm} ({share:.1}% of cell P&L)\n",
                                                imp * 100.0
                                            ));
                                            driver_rows.push(TraceableCalculationRow {
                                                item: (*tk).clone(),
                                                value: *imp,
                                                display: format!("{:+.2} pp{dm}", imp * 100.0),
                                                detail: format!("{share:.1}% share of cell P&L"),
                                            });
                                        }
                                    } else if let (Some(ref td), Some(tv)) =
                                        (&cell.top_driver_ticker, cell.top_driver_pnl_pct)
                                    {
                                        driver_lines.push_str(&format!(
                                            "- Top stored driver: `{td}` ({:+.2} pp). *Full per-holding attribution was not stored on this legacy grid cell; branch from this cell to compute a full waterfall.*\n",
                                            tv * 100.0
                                        ));
                                        driver_rows.push(TraceableCalculationRow {
                                            item: td.clone(),
                                            value: tv,
                                            display: format!("{:+.2} pp", tv * 100.0),
                                            detail: "Top stored driver (legacy cell)".to_string(),
                                        });
                                    } else {
                                        driver_lines.push_str(
                                            "- *Per-holding attribution is unavailable on this stored cell; use 'Branch from cell' to compute a full standalone attribution run.*\n",
                                        );
                                    }

                                    let baseline_ref_line = if let Some(bp) = hm.parent_baseline_pnl_pct
                                    {
                                        let bp_m = nav_c
                                            .map(|n| format!(" ({})", format_signed_money(bp * n, &disp_ccy)))
                                            .unwrap_or_default();
                                        let delta_vs_parent = (cell.pnl_pct - bp) * 100.0;
                                        if lang == "ja" {
                                            format!(
                                                "- **親基準ケース（`{}`）:** {:+.2}%{}（親比 **{delta_vs_parent:+.2} pp**；親座標 {} = {}, {} = {}、グリッド上は{}）\n",
                                                hm.parent_run_id,
                                                bp * 100.0,
                                                bp_m,
                                                hm.x_factor,
                                                hm.parent_x_label.as_deref().unwrap_or("—"),
                                                hm.y_factor,
                                                hm.parent_y_label.as_deref().unwrap_or("—"),
                                                if hm.parent_exact_on_grid { "厳密一致" } else { "最近傍グリッド点のみ" }
                                            )
                                        } else {
                                            format!(
                                                "- **True Parent Baseline (`{}`):** {:+.2}%{} (**{delta_vs_parent:+.2} pp** vs parent; parent {} = {}, {} = {}; {})\n",
                                                hm.parent_run_id,
                                                bp * 100.0,
                                                bp_m,
                                                hm.x_factor,
                                                hm.parent_x_label.as_deref().unwrap_or("—"),
                                                hm.y_factor,
                                                hm.parent_y_label.as_deref().unwrap_or("—"),
                                                if hm.parent_exact_on_grid {
                                                    "exact match on grid"
                                                } else {
                                                    "parent sits off-grid; nearest grid point labeled separately"
                                                }
                                            )
                                        }
                                    } else {
                                        String::new()
                                    };

                                    let excl_str = if active_run.warnings.is_empty() {
                                        if lang == "ja" {
                                            "除外・警告なし".to_string()
                                        } else {
                                            "None".to_string()
                                        }
                                    } else {
                                        active_run.warnings.join("; ")
                                    };
                                    let calc_link = format!(
                                        "/?analysis={}&run={}&chart={}",
                                        active_run.analysis_id, active_run.run_id, hm_chart.chart_id
                                    );

                                    if lang == "ja" {
                                        answer_md = format!(
                                            "### 選択セル ({ri}, {ci}) の内訳（読み取り専用 · $0 · 新規ラン作成なし）\n\
                                            - **適用ショック:** `{}` = **{}**（native `{:+.6}`）、`{}` = **{}**（native `{:+.6}`） · **期間:** {}\n\
                                            - **ポートフォリオ損益:** **{:+.2}%**{rep}\n\
                                            {baseline_ref_line}\
                                            - **銘柄別寄与:**\n{driver_lines}\
                                            - **除外・データ注記:** {excl_str}\n\
                                            - **根拠データ:** [計算結果を開く]({calc_link})\n",
                                            cell.x_factor,
                                            cell.x_label,
                                            cell.x_shock_native,
                                            cell.y_factor,
                                            cell.y_label,
                                            cell.y_shock_native,
                                            active_run.horizon_label,
                                            cell.pnl_pct * 100.0,
                                        );
                                    } else {
                                        answer_md = format!(
                                            "### Selected Heatmap Cell ({ri}, {ci}) — Read-Only Explanation ($0 · Zero New Runs)\n\
                                            - **Cell Shocks:** `{}` = **{}** (native `{:+.6}`), `{}` = **{}** (native `{:+.6}`) · **Horizon:** {}\n\
                                            - **Portfolio P&L:** **{:+.2}%**{rep}\n\
                                            {baseline_ref_line}\
                                            - **Holding-Level Drivers:**\n{driver_lines}\
                                            - **Exclusions / Warnings:** {excl_str}\n\
                                            - **Underlying Calculation:** [Open pinned heatmap]({calc_link})\n",
                                            cell.x_factor,
                                            cell.x_label,
                                            cell.x_shock_native,
                                            cell.y_factor,
                                            cell.y_label,
                                            cell.y_shock_native,
                                            active_run.horizon_label,
                                            cell.pnl_pct * 100.0,
                                        );
                                    }
                                    resolved_selection_ctx = Some(SelectionContext {
                                        analysis_id: Some(active_run.analysis_id.clone()),
                                        run_id: Some(active_run.run_id.clone()),
                                        chart_id: Some(hm_chart.chart_id.clone()),
                                        chart_version: Some(hm_chart.chart_version),
                                        mark_type: Some("heatmap_cell".to_string()),
                                        mark_id: Some(format!("cell_{ri}_{ci}")),
                                        row_idx: Some(ri),
                                        col_idx: Some(ci),
                                        x_factor: Some(cell.x_factor.clone()),
                                        x_shock_native: Some(cell.x_shock_native),
                                        y_factor: Some(cell.y_factor.clone()),
                                        y_shock_native: Some(cell.y_shock_native),
                                        comparison_id: None,
                                        baseline_run_id: None,
                                        target_run_id: None,
                                    });
                                    facts.push(TraceableFact {
                                        label: format!(
                                            "Heatmap cell ({ri}, {ci}): {} {}, {} {}",
                                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                                        ),
                                        value_display: format!("{:+.2}%{rep}", cell.pnl_pct * 100.0),
                                        run_id: active_run.run_id.clone(),
                                        metric: "sensitivity_heatmap_cell".to_string(),
                                        formula: format!(
                                            "Stored exact reprice with {}={:+.6} ({}) and {}={:+.6} ({}), other parent shocks fixed",
                                            cell.x_factor,
                                            cell.x_shock_native,
                                            cell.x_label,
                                            cell.y_factor,
                                            cell.y_shock_native,
                                            cell.y_label
                                        ),
                                        denominator: nav_c.map(|n| format_money(n, &disp_ccy)),
                                        sign_convention: "Negative = portfolio loss".to_string(),
                                        currency: disp_ccy.clone(),
                                        horizon: active_run.horizon_label.clone(),
                                        exclusions: active_run.warnings.clone(),
                                        rows: driver_rows,
                                    });
                                    let mut out_hm = hm_chart.clone();
                                    out_hm.selected_id = Some(format!("cell_{ri}_{ci}"));
                                    chart_out = Some(out_hm);
                                } else {
                                    answer_md = if lang == "ja" {
                                        format!(
                                            "指定されたセル ({ri}, {ci}) はこの {}×{} グリッドの範囲外です。有効なセルを選択してください（変更なし）。",
                                            hm.y_steps_label.len(),
                                            hm.x_steps_label.len()
                                        )
                                    } else {
                                        format!(
                                            "Cell ({ri}, {ci}) is out of range for this {}×{} heatmap. Please select a valid cell (zero state changed).",
                                            hm.y_steps_label.len(),
                                            hm.x_steps_label.len()
                                        )
                                    };
                                    chart_out = Some(hm_chart.clone());
                                }
                            }
                        }
                    }
                }
            }

            // 3. Phase 75–77 "Why did my result change?" ordered comparison & reconciled A -> B bridge
            // STRICTLY READ-ONLY: preserves ALL saved comparison members (e.g. all 6 runs in a saved
            // matrix) and NEVER overwrites or shrinks saved `thread.comparisons` membership!
            if answer_md.is_empty() && asks_why_changed {
                let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let mut baseline_opt: Option<AnalysisRunRecord> = None;
                let mut target_run = active_run.clone();
                let mut saved_pv: Option<PersistedComparisonView> = None;
                let mut saved_member_runs: Vec<AnalysisRunRecord> = Vec::new();
                let mut stale_missing: Vec<String> = Vec::new();

                if let Some(ref sc) = input.selection_context {
                    if let Some(ref cid) = sc.comparison_id {
                        if let Some(pv) = thread.comparisons.iter().find(|c| &c.comparison_id == cid) {
                            saved_pv = Some(pv.clone());
                            let member_ids: Vec<String> = if pv.run_ids.len() >= 2 {
                                pv.run_ids.clone()
                            } else {
                                vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                            };
                            for rid in &member_ids {
                                if let Some(r) =
                                    get_cached_analysis_run(state, owner_id, rid).await?
                                {
                                    saved_member_runs.push(r);
                                } else {
                                    stale_missing.push(rid.clone());
                                }
                            }
                            baseline_opt = saved_member_runs
                                .iter()
                                .find(|r| r.run_id == pv.baseline_run_id)
                                .cloned();
                            if let Some(tr) = saved_member_runs
                                .iter()
                                .find(|r| r.run_id == pv.target_run_id)
                                .cloned()
                            {
                                target_run = tr;
                            }
                        }
                    }
                    // Explicit pair focus overrides baseline/target WITHOUT discarding saved_member_runs!
                    if let Some(ref bid) = sc.baseline_run_id {
                        if let Some(br) = get_cached_analysis_run(state, owner_id, bid).await? {
                            baseline_opt = Some(br);
                        }
                    }
                    if let Some(ref tid) = sc.target_run_id {
                        if let Some(tr) = get_cached_analysis_run(state, owner_id, tid).await? {
                            target_run = tr;
                        }
                    }
                }
                // If asking specifically about the rebound / rally pair inside an active saved matrix,
                // focus that pair while keeping ALL saved members intact!
                if let Some(ref pv) = saved_pv {
                    let asks_rebound_pair = (lower_p.contains("rebound")
                        || lower_p.contains("rally")
                        || prompt.contains("反発"))
                        && input
                            .selection_context
                            .as_ref()
                            .is_none_or(|sc| sc.baseline_run_id.is_none() && sc.target_run_id.is_none());
                    if asks_rebound_pair && saved_member_runs.len() >= 2 {
                        if let Some(mat) = crate::analysis_matrix::build_matched_matrix_with_options(
                            &saved_member_runs,
                            pv.reference_run_id.as_deref(),
                            &[],
                            &disp_ccy,
                            &lang,
                        ) {
                            if let Some(rebound_diff) = mat
                                .portfolio_effects_by_col
                                .iter()
                                .find(|d| d.market_regime.as_deref() == Some("gain"))
                            {
                                if let (Some(from_id), Some(to_id)) = (
                                    rebound_diff.from_run_id.as_deref(),
                                    rebound_diff.to_run_id.as_deref(),
                                ) {
                                    if let (Some(br), Some(tr)) = (
                                        saved_member_runs
                                            .iter()
                                            .find(|r| r.run_id == from_id)
                                            .cloned(),
                                        saved_member_runs
                                            .iter()
                                            .find(|r| r.run_id == to_id)
                                            .cloned(),
                                    ) {
                                        baseline_opt = Some(br);
                                        target_run = tr;
                                    }
                                }
                            }
                        }
                    }
                }
                if baseline_opt.is_none() {
                    if let Some(hint) = parsed
                        .baseline_branch_hint
                        .as_deref()
                        .or(parsed.target_branch_hint.as_deref())
                    {
                        baseline_opt =
                            resolve_thread_branch_by_hint(&thread_runs, &target_run, hint);
                    }
                }
                if baseline_opt.is_none() {
                    if let Some(ref pid) = target_run.parent_run_id {
                        baseline_opt = get_cached_analysis_run(state, owner_id, pid).await?;
                    }
                }
                if baseline_opt.is_none() {
                    baseline_opt = thread_runs
                        .iter()
                        .find(|r| r.run_id != target_run.run_id)
                        .cloned();
                }

                // If no explicit `run_id` was passed and Step C left cursor on original A while user
                // asks "versus the original", advance target to the latest edited stress run.
                if eff_run_id.is_none() {
                    if let Some(ref base_r) = baseline_opt {
                        if base_r.run_id == target_run.run_id {
                            if let Some(edited) =
                                resolve_thread_branch_by_hint(&thread_runs, &target_run, "last_edit")
                                    .or_else(|| {
                                        thread_runs
                                            .iter()
                                            .rev()
                                            .find(|r| r.run_id != base_r.run_id)
                                            .cloned()
                                    })
                            {
                                target_run = edited;
                            }
                        }
                    }
                }

                if let Some(baseline_run) = baseline_opt {
                    let eff_group_by = if !parsed.selected_factors.is_empty()
                        && parsed.group_by.is_none()
                    {
                        "factor".to_string()
                    } else {
                        parsed
                            .group_by
                            .clone()
                            .unwrap_or_else(|| "holding".to_string())
                    };
                    let cmp_opts = CompareRequestOptions {
                        display_currency: Some(disp_ccy.clone()),
                        top_n: parsed.top_n,
                        ranking_mode: parsed
                            .ranking_mode
                            .clone()
                            .unwrap_or_else(|| "abs_delta".to_string()),
                        group_by: eff_group_by.clone(),
                        factor_method: parsed
                            .factor_method
                            .clone()
                            .unwrap_or_else(|| "direct".to_string()),
                        expand_other: parsed.expand_other,
                        swap: parsed.swap_comparison,
                        selected_mark_id: eff_selected_id.clone(),
                        existing_comparison_id: saved_pv
                            .as_ref()
                            .map(|p| p.comparison_id.clone()),
                        comparison_mode: parsed.comparison_mode.clone().or_else(|| {
                            saved_pv
                                .as_ref()
                                .and_then(|p| p.comparison_mode.clone())
                        }),
                        sort_metric: parsed.sort_metric.clone().or_else(|| {
                            saved_pv.as_ref().and_then(|p| p.sort_metric.clone())
                        }),
                        asks_why_interaction: parsed.asks_why_interaction,
                        stale_or_missing_run_ids: stale_missing,
                        reference_run_id: saved_pv
                            .as_ref()
                            .and_then(|p| p.reference_run_id.clone()),
                        threshold_rules: saved_pv
                            .as_ref()
                            .map(|p| p.threshold_rules.clone())
                            .unwrap_or_default(),
                        settings_version: saved_pv
                            .as_ref()
                            .map(|p| p.settings_version.max(1))
                            .unwrap_or(1),
                        previous_threshold_rules: saved_pv
                            .as_ref()
                            .map(|p| p.previous_threshold_rules.clone())
                            .unwrap_or_default(),
                        previous_settings_version: saved_pv
                            .as_ref()
                            .and_then(|p| p.previous_settings_version),
                        lang: lang.clone(),
                        ..Default::default()
                    };
                    let cmp = if saved_member_runs.len() >= 2 {
                        compute_comparison_set(
                            &saved_member_runs,
                            Some(&baseline_run.run_id),
                            Some(&target_run.run_id),
                            &cmp_opts,
                        )?
                    } else {
                        compute_ordered_comparison(&baseline_run, &target_run, &[], &cmp_opts)?
                    };
                    // NEVER overwrite an existing multi-run saved comparison during a read-only
                    // selection/explain! Only register a brand-new view when none existed.
                    if saved_pv.is_none() {
                        if let Some(ref pv) = cmp.persisted_view {
                            upsert_thread_comparison(&mut thread, pv.clone());
                        }
                    }

                    // Single-mark drilldown (e.g., clicking NVDA -> "Why did NVDA get worse?", or
                    // asking "How much of the change vs original was due to USD/JPY?")
                    let single_mark_target: Option<String> = if !parsed.selected_factors.is_empty()
                        && parsed.top_n.is_none()
                        && !parsed.include_other
                    {
                        Some(format!("factor:{}", parsed.selected_factors[0]))
                    } else if input
                        .selection_context
                        .as_ref()
                        .and_then(|sc| sc.mark_type.as_deref())
                        == Some("comparison_delta_bar")
                    {
                        eff_selected_id.clone()
                    } else if parsed.selected_tickers.len() == 1
                        && parsed.top_n.is_none()
                        && !parsed.include_other
                    {
                        parsed.selected_tickers.first().cloned()
                    } else if eff_selected_id.as_deref().is_some_and(|sid| {
                        !sid.starts_with("__")
                            && !sid.to_ascii_lowercase().starts_with("cell_")
                            && parsed.top_n.is_none()
                            && !parsed.include_other
                    }) {
                        eff_selected_id.clone()
                    } else {
                        None
                    };

                    if let Some(ref mk) = single_mark_target {
                        if let Some((mk_md, mk_facts)) = explain_comparison_mark(&cmp, mk, &lang) {
                            answer_md = mk_md;
                            facts = mk_facts;
                        }
                    }
                    if answer_md.is_empty() {
                        answer_md = cmp.summary_markdown.clone();
                        facts = cmp.facts.clone();
                    }

                    // Honest account grouping notice when user asks "group the rest by account"
                    if parsed.group_by.as_deref() == Some("account") {
                        let has_accounts = target_run
                            .resolved_positions
                            .iter()
                            .any(|p| p.account.as_deref().is_some_and(|a| !a.trim().is_empty()));
                        if has_accounts {
                            let mut by_acct: IndexMap<String, f64> = IndexMap::new();
                            if let Some(ref hb) = cmp.holdings_breakdown {
                                for r in &hb.all_rows {
                                    let acct = r
                                        .account
                                        .clone()
                                        .unwrap_or_else(|| "Unassigned".to_string());
                                    *by_acct.entry(acct).or_insert(0.0) += r.delta_pct;
                                }
                            }
                            let nav_b = target_run
                                .nav_reporting
                                .and_then(|n| translate_run_amount(&target_run, n, &disp_ccy))
                                .map(|(v, _, _)| v);
                            answer_md.push_str(if lang == "ja" {
                                "\n**口座別グループ集計:**\n"
                            } else {
                                "\n**Grouped by Account (from recorded multi-account positions):**\n"
                            });
                            for (acct, dpct) in by_acct {
                                let m = nav_b
                                    .map(|n| format!(" ({})", format_signed_money(dpct * n, &disp_ccy)))
                                    .unwrap_or_default();
                                answer_md.push_str(&format!(
                                    "- `{acct}`: **{:+.4} pp**{m}\n",
                                    dpct * 100.0
                                ));
                            }
                        } else {
                            answer_md.push_str(if lang == "ja" {
                                "\n> *口座別集計不可:* このランはウェイト基準（単一・仮想構成比）のため、複数口座の保有明細データがありません。口座別に集計するには保存済みの複数口座ポートフォリオまたはグループを選択してください。\n"
                            } else {
                                "\n> *Account grouping unavailable:* This run is weights-only (`holdings_basis = hypothetical_weights`) with no recorded account-level positions. Select a saved multi-account portfolio or household group to break changes down by account.\n"
                            });
                        }
                    }

                    let mut out_charts = Vec::new();
                    if parsed.group_by.as_deref() == Some("factor") {
                        if let Some(ref fc) = cmp.factors_chart {
                            out_charts.push(fc.clone());
                        }
                        if let Some(ref hc) = cmp.holdings_chart {
                            out_charts.push(hc.clone());
                        }
                    } else {
                        if let Some(ref hc) = cmp.holdings_chart {
                            out_charts.push(hc.clone());
                        }
                        if let Some(ref fc) = cmp.factors_chart {
                            out_charts.push(fc.clone());
                        }
                    }
                    if out_charts.is_empty() {
                        out_charts.push(cmp.chart.clone());
                    }
                    resolved_selection_ctx = Some(SelectionContext {
                        analysis_id: Some(target_run.analysis_id.clone()),
                        run_id: Some(target_run.run_id.clone()),
                        chart_id: out_charts.first().map(|c| c.chart_id.clone()),
                        chart_version: out_charts.first().map(|c| c.chart_version),
                        mark_type: single_mark_target
                            .as_ref()
                            .map(|_| "comparison_delta_bar".to_string()),
                        mark_id: single_mark_target,
                        row_idx: None,
                        col_idx: None,
                        x_factor: None,
                        x_shock_native: None,
                        y_factor: None,
                        y_shock_native: None,
                        comparison_id: cmp.comparison_id.clone(),
                        baseline_run_id: cmp.baseline_run_id.clone(),
                        target_run_id: cmp.target_run_id.clone(),
                    });
                    result_run = target_run;
                    chart_out = out_charts.first().cloned();
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                }
            }

            // 4. Phase 75 Single-run ranked Top-N + Other (e.g. JA Top-2 + Other in SGD, zero identity FX!)
            if answer_md.is_empty()
                && (parsed.top_n.is_some()
                    || parsed.include_other
                    || parsed.ranking_mode.as_deref() == Some("largest_loss"))
                && active_run.payload.get("portfolio_pnl").is_some()
            {
                let (md, f, ch) = explain_single_run_ranked(
                    &active_run,
                    parsed.top_n.unwrap_or(3),
                    parsed.ranking_mode.as_deref(),
                    &disp_ccy,
                    &lang,
                );
                answer_md = md;
                facts = f;
                chart_out = Some(ch.clone());
                charts_out = vec![ch];
            }

            // 5. Holding / waterfall / scatter / frontier / distribution / comparison mark explanation
            if answer_md.is_empty() {
                // Check if selection is a frontier point or distribution bin on non-stress runs
                if let Some(ref sel_id) = eff_selected_id {
                    if let Some(pt) = active_run
                        .charts
                        .iter()
                        .flat_map(|c| c.series.iter())
                        .flat_map(|s| s.points.iter())
                        .find(|p| p.id.eq_ignore_ascii_case(sel_id) || p.label.eq_ignore_ascii_case(sel_id))
                    {
                        if active_run.analysis_kind == AnalysisKind::Optimization
                            || pt.category.as_deref() == Some("tail_risk")
                            || pt.category.as_deref() == Some("feasible")
                            || pt.category.as_deref() == Some("infeasible")
                        {
                            answer_md = format!(
                                "### Selected Mark `{}` (Read-Only · $0 · Zero New Runs)\n- **Value:** {:.2}%{}\n- **Status / Detail:** {}\n",
                                pt.label,
                                pt.value * 100.0,
                                pt.secondary_value
                                    .map(|sv| format!(" (secondary: {:.4})", sv))
                                    .unwrap_or_default(),
                                pt.detail.as_deref().unwrap_or("Stored chart point")
                            );
                            chart_out = active_run.charts.first().cloned();
                        }
                    }
                }
            }
            if answer_md.is_empty() {
                let (md, f) = build_explain_tickers_answer(
                    &active_run,
                    &parsed.selected_tickers,
                    eff_selected_id.as_deref(),
                    &disp_ccy,
                    &lang,
                );
                answer_md = md;
                facts = f;
                // Rebuild chart in effective `disp_ccy` so currency never goes stale!
                let ch = build_chart_spec_for_run(
                    &active_run,
                    AnalysisChartType::PnlWaterfall,
                    Some(&disp_ccy),
                    parsed.top_n,
                    Some("holding"),
                    eff_selected_id.as_deref(),
                    &lang,
                    &[],
                );
                chart_out = Some(ch);
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::EditShocks => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let mut overrides = parsed.factor_overrides.clone();
            let deltas = parsed.factor_deltas.clone();
            let mut locks = parsed.locked_factors.clone();
            let mut label = if lang == "ja" {
                "編集ケース".to_string()
            } else {
                "Edited Case".to_string()
            };
            let mut compare_all_three = false;

            if overrides.is_empty() && deltas.is_empty() {
                // Fast thread-scoped lookup (ZERO full-collection scan!)
                let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let latest_patch = state
                    .get_run_reviews(&active_run.run_id)
                    .into_iter()
                    .rev()
                    .chain(
                        thread
                            .run_ids
                            .iter()
                            .rev()
                            .flat_map(|rid| state.get_run_reviews(rid).into_iter().rev()),
                    )
                    .chain(active_run.reviews.iter().rev().cloned())
                    .chain(
                        thread_runs
                            .iter()
                            .flat_map(|r| r.reviews.iter().rev().cloned()),
                    )
                    .find_map(|rev| rev.suggested_patch);
                if let Some(patch) = latest_patch {
                    overrides = patch.factor_overrides;
                    locks = patch.preserved_locks;
                    label = format!("Gemini Reviewed ({})", patch.label);
                    compare_all_three = true;
                } else {
                    return Err(ApiError::bad_request(
                        "No validated Gemini alternative patch or explicit factor overrides found to branch from.",
                    ));
                }
            }

            let (child, diff) = Box::pin(branch_stress_run(
                state,
                owner_id,
                &active_run,
                &overrides,
                &deltas,
                &locks,
                !parsed.keep_other_shocks_fixed && !compare_all_three && deltas.is_empty(),
                label,
                AnalysisOperationKind::Branch,
                &lang,
            ))
            .await?;

            assumption_diff = diff;
            result_run = child.clone();

            let mut cmp_runs = Vec::new();
            if compare_all_three {
                let all_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                for r in all_runs {
                    if r.analysis_kind == AnalysisKind::Stress {
                        cmp_runs.push(r);
                    }
                }
            } else {
                cmp_runs.push(active_run.clone());
            }
            if !cmp_runs.iter().any(|r| r.run_id == child.run_id) {
                cmp_runs.push(child.clone());
            }
            if cmp_runs.len() >= 2 {
                let cmp =
                    compare_analysis_runs_impl(&cmp_runs, Some(&turn_disp_ccy), &lang)?;
                if let Some(ref pv) = cmp.persisted_view {
                    upsert_thread_comparison(&mut thread, pv.clone());
                }
                let diff_summary: Vec<String> = assumption_diff
                    .iter()
                    .map(|d| {
                        format!(
                            "`{}`: {} → {}{}",
                            d.key,
                            d.before_display,
                            d.after_display,
                            if d.locked { " [LOCKED]" } else { "" }
                        )
                    })
                    .collect();
                let fixed_count = child
                    .factor_shocks
                    .len()
                    .saturating_sub(assumption_diff.len());
                answer_md = format!(
                    "Created immutable child branch **{}** (`{}` from parent `{}`; {} other shocks kept fixed; cost $0.00).\n- **Applied Diff:** {}\n\n{}",
                    child.branch_label,
                    child.run_id,
                    active_run.run_id,
                    fixed_count,
                    diff_summary.join(" · "),
                    cmp.summary_markdown
                );
                facts = cmp.facts.clone();
                let mut out_charts = Vec::new();
                if let Some(ref hc) = cmp.holdings_chart {
                    out_charts.push(hc.clone());
                }
                if let Some(ref fc) = cmp.factors_chart {
                    out_charts.push(fc.clone());
                }
                chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            } else {
                chart_out = child.charts.first().cloned();
                answer_md = format!("Created immutable child branch `{}`.", child.run_id);
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::GenerateSensitivityHeatmap => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let xf = parsed.heatmap_x_factor.as_deref().unwrap_or("USDJPY");
            let xr = parsed.heatmap_x_range_pct.unwrap_or((-10.0, 10.0, 5.0));
            let yf = parsed.heatmap_y_factor.as_deref().unwrap_or("SPY");
            let yr = parsed.heatmap_y_range_pct.unwrap_or((-20.0, 0.0, 5.0));
            let (child, hm_chart) = Box::pin(generate_sensitivity_heatmap_run(
                state,
                owner_id,
                &active_run,
                xf,
                xr,
                yf,
                yr,
                &lang,
            ))
            .await?;
            let worst_exp = hm_chart
                .heatmap
                .as_ref()
                .map(|g| g.worst_cell_explanation.clone())
                .unwrap_or_default();
            answer_md = format!(
                "Generated exact **{}** sensitivity heatmap (`{}`) from pinned parent `{}` (all cells repriced with Nami's factor engine; zero AI calls; original locks preserved).\n\n{}",
                hm_chart.aggregation, child.run_id, active_run.run_id, worst_exp
            );
            result_run = child;
            chart_out = Some(hm_chart);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::CompleteMatrixCell => Box::pin(async {
            // Explicitly create the single missing cell in a 2×2 Portfolio × Market-Assumptions
            // comparison grid (strictly $0, idempotent via request_id or signature match).
            let prev_view = input
                .selection_context
                .as_ref()
                .and_then(|sc| sc.comparison_id.as_deref())
                .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                .or_else(|| thread.comparisons.last())
                .cloned();
            let base_runs: Vec<AnalysisRunRecord> = if let Some(ref pv) = prev_view {
                let ids = if pv.run_ids.len() >= 2 {
                    pv.run_ids.clone()
                } else {
                    vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                };
                load_thread_runs(state, owner_id, &ids).await
            } else {
                load_thread_runs(state, owner_id, &thread.run_ids)
                    .await
                    .into_iter()
                    .filter(|r| {
                        matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                    })
                    .collect()
            };
            let matrix_opt = build_matched_matrix(&base_runs, &turn_disp_ccy, &lang);
            let missing_offer = matrix_opt.as_ref().and_then(|m| {
                m.cells
                    .iter()
                    .find_map(|c| c.missing_offer.as_ref())
                    .cloned()
            });
            if let Some(offer) = missing_offer {
                let shock_parent =
                    get_cached_analysis_run(state, owner_id, &offer.parent_run_id).await?;
                let port_source =
                    get_cached_analysis_run(state, owner_id, &offer.portfolio_source_run_id)
                        .await?;
                if let (Some(sp), Some(ps)) = (shock_parent, port_source) {
                    op_kind = AnalysisOperationKind::Branch;
                    let completed = Box::pin(complete_matrix_cell_run(
                        state,
                        owner_id,
                        &sp,
                        &ps,
                        input.request_id.as_deref(),
                        None,
                        &lang,
                    ))
                    .await?;
                    let child = *completed.child;
                    assumption_diff = completed.diff;
                    result_run = child.clone();
                    let mut all_runs = base_runs;
                    if !all_runs.iter().any(|r| r.run_id == child.run_id) {
                        all_runs.push(child.clone());
                    }
                    let cmp = compute_comparison_set(
                        &all_runs,
                        None,
                        None,
                        &CompareRequestOptions {
                            display_currency: Some(turn_disp_ccy.clone()),
                            comparison_mode: Some("matrix".to_string()),
                            existing_comparison_id: prev_view.as_ref().map(|p| p.comparison_id.clone()),
                            reference_run_id: prev_view.as_ref().and_then(|p| p.reference_run_id.clone()),
                            threshold_rules: prev_view
                                .as_ref()
                                .map(|p| p.threshold_rules.clone())
                                .unwrap_or_default(),
                            lang: lang.clone(),
                            ..Default::default()
                        },
                    )?;
                    if let Some(ref pv) = cmp.persisted_view {
                        upsert_thread_comparison(&mut thread, pv.clone());
                    }
                    let prefix = if lang == "ja" {
                        format!(
                            "欠損ケース **{}**（`{}`）を{}しました（$0・ロック維持: `{}`）。\n\n",
                            child.branch_label,
                            child.run_id,
                            if completed.idempotent_hit {
                                "既存の一致ランから再利用"
                            } else {
                                "作成"
                            },
                            if child.locked_factors.is_empty() {
                                "なし".to_string()
                            } else {
                                child.locked_factors.join(", ")
                            }
                        )
                    } else {
                        format!(
                            "{} missing matched case **{}** (`{}`, $0, preserved locks: `{}`).\n\n",
                            if completed.idempotent_hit {
                                "Reused existing matching run for"
                            } else {
                                "Created single missing matched case"
                            },
                            child.branch_label,
                            child.run_id,
                            if child.locked_factors.is_empty() {
                                "none".to_string()
                            } else {
                                child.locked_factors.join(", ")
                            }
                        )
                    };
                    answer_md = format!("{prefix}{}", cmp.summary_markdown);
                    facts = cmp.facts.clone();
                    let primary = cmp
                        .holdings_chart
                        .clone()
                        .unwrap_or_else(|| cmp.chart.clone());
                    chart_out = Some(primary.clone());
                    charts_out = vec![primary];
                    comparison_out = Some(Box::new(cmp));
                } else {
                    answer_md = if lang == "ja" {
                        "欠損ケースの作成元となる親ランが見つかりませんでした。".to_string()
                    } else {
                        "Could not locate the source portfolio and shock runs required to complete the missing cell.".to_string()
                    };
                }
            } else {
                answer_md = if lang == "ja" {
                    "現在の比較マトリクスに欠損セルはありません（新規ラン作成なし・$0）。".to_string()
                } else {
                    "No missing cell remains in the active comparison matrix (0 runs created, $0).".to_string()
                };
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::CompareRuns
        | AnalysisActionKind::FindFeasibleSize
        | AnalysisActionKind::TestSizeAcrossMarkets => Box::pin(async {
            let all_stress: Vec<AnalysisRunRecord> =
                load_thread_runs(state, owner_id, &thread.run_ids)
                    .await
                    .into_iter()
                    .filter(|r| {
                        matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                    })
                    .collect();

            // Resolve persisted comparison view first so saved 6-case membership AND active
            // limits survive every follow-up turn without ever absorbing newer unrelated branches!
            let prev_view = eff_comparison_id
                .as_deref()
                .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                .or_else(|| {
                    if parsed.swap_comparison
                        || parsed.expand_other
                        || parsed.asks_why_interaction
                        || parsed.threshold_mutation.is_some()
                        || input.threshold_mutation.is_some()
                        || parsed.sizing_request.is_some()
                        || input.sizing_request.is_some()
                        || parsed.kind == AnalysisActionKind::FindFeasibleSize
                        || parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets
                    {
                        thread
                            .comparisons
                            .iter()
                            .rev()
                            .find(|c| {
                                c.run_ids.len() >= 3
                                    || matches!(
                                        c.comparison_mode.as_deref(),
                                        Some("matrix") | Some("matrix_2x2")
                                    )
                            })
                            .or_else(|| thread.comparisons.last())
                    } else if let Some(req_n) = parsed.requested_case_count {
                        thread
                            .comparisons
                            .iter()
                            .rev()
                            .find(|c| c.run_ids.len() == req_n)
                    } else if matches!(
                        parsed.comparison_mode.as_deref(),
                        Some("matrix") | Some("matrix_2x2")
                    ) {
                        thread.comparisons.iter().rev().find(|c| {
                            c.run_ids.len() >= 3
                                || matches!(
                                    c.comparison_mode.as_deref(),
                                    Some("matrix") | Some("matrix_2x2")
                                )
                        })
                    } else {
                        None
                    }
                })
                .cloned();

            let mut cmp_runs: Vec<AnalysisRunRecord> = Vec::new();
            let mut explicit_base_id: Option<String> = None;
            let mut explicit_targ_id: Option<String> = None;
            let mut existing_cmp_id: Option<String> = None;
            let mut stale_missing: Vec<String> = Vec::new();

            if !parsed.secondary_run_ids.is_empty() {
                for label in &parsed.secondary_run_ids {
                    let picked = match label.as_str() {
                        "A" | "original" => all_stress.first().cloned(),
                        "B" | "last_edit" => all_stress.get(1).cloned(),
                        "C" | "gemini" => all_stress
                            .iter()
                            .rev()
                            .find(|r| {
                                let l = r.branch_label.to_ascii_lowercase();
                                l.contains("gemini") || l.contains("review")
                            })
                            .cloned()
                            .or_else(|| all_stress.get(2).cloned()),
                        "D" => all_stress.get(3).cloned(),
                        _ => all_stress.iter().find(|r| &r.run_id == label).cloned(),
                    };
                    if let Some(r) = picked {
                        if !cmp_runs.iter().any(|x| x.run_id == r.run_id) {
                            cmp_runs.push(r);
                        }
                    }
                }
                if cmp_runs.len() == 2 {
                    explicit_base_id = Some(cmp_runs[0].run_id.clone());
                    explicit_targ_id = Some(cmp_runs[1].run_id.clone());
                }
            } else if let Some(ref pv) = prev_view {
                existing_cmp_id = Some(pv.comparison_id.clone());
                let ids = if pv.run_ids.len() >= 2 {
                    pv.run_ids.clone()
                } else {
                    vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                };
                for rid in &ids {
                    if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                        cmp_runs.push(r);
                    } else {
                        stale_missing.push(rid.clone());
                    }
                }
                if parsed.swap_comparison || parsed.expand_other {
                    explicit_base_id = Some(pv.baseline_run_id.clone());
                    explicit_targ_id = Some(pv.target_run_id.clone());
                }
            }

            if cmp_runs.len() < 2 {
                if let Some(req_n) = parsed.requested_case_count {
                    if all_stress.len() >= req_n && req_n >= 2 {
                        cmp_runs = all_stress.iter().take(req_n).cloned().collect();
                    } else {
                        cmp_runs = all_stress.iter().take(6).cloned().collect();
                    }
                } else {
                    cmp_runs = all_stress.iter().take(6).cloned().collect();
                }
            }

            if cmp_runs.len() >= 2 {
                let existing_rules = prev_view
                    .as_ref()
                    .map(|p| p.threshold_rules.clone())
                    .unwrap_or_default();
                let existing_prev_rules = prev_view
                    .as_ref()
                    .map(|p| p.previous_threshold_rules.clone())
                    .unwrap_or_default();
                let existing_prev_ver =
                    prev_view.as_ref().and_then(|p| p.previous_settings_version);
                let cur_ver = prev_view
                    .as_ref()
                    .map(|p| p.settings_version.max(1))
                    .unwrap_or(1);

                if let Some(exp) = input.expected_settings_version {
                    if exp != cur_ver {
                        return Err(ApiError::conflict(format!(
                            "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_ver}. Reload to sync."
                        )));
                    }
                }

                let mut active_mutation = input
                    .threshold_mutation
                    .clone()
                    .or_else(|| parsed.threshold_mutation.clone());
                if let Some(ref mut m) = active_mutation {
                    if m.expected_settings_version.is_none() {
                        m.expected_settings_version = input.expected_settings_version;
                    }
                }
                let eff_is_preview = input.is_preview
                    || parsed.is_preview_request
                    || active_mutation.as_ref().is_some_and(|m| m.is_preview);

                let (
                    effective_rules,
                    limit_changes,
                    next_ver,
                    next_prev_rules,
                    next_prev_ver,
                    rules_mutated,
                ) = if let Some(ref m) = active_mutation {
                    let (nr, chg, changed) = apply_threshold_mutation(
                        &existing_rules,
                        &existing_prev_rules,
                        cur_ver,
                        m,
                        &turn_disp_ccy,
                    )?;
                    if eff_is_preview {
                        (
                            nr,
                            chg,
                            cur_ver,
                            existing_prev_rules,
                            existing_prev_ver,
                            false,
                        )
                    } else if changed {
                        (nr, chg, cur_ver + 1, existing_rules, Some(cur_ver), true)
                    } else {
                        (
                            nr,
                            chg,
                            cur_ver,
                            existing_prev_rules,
                            existing_prev_ver,
                            false,
                        )
                    }
                } else {
                    (
                        existing_rules,
                        Vec::new(),
                        cur_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                };

                if rules_mutated {
                    if let Some(ref cid) = existing_cmp_id {
                        state
                            .analysis_review_cache
                            .clear_tab_previews_for_comparison(owner_id, cid);
                    }
                }

                let eff_tab_id = input
                    .client_tab_id
                    .as_deref()
                    .or_else(|| {
                        input
                            .sizing_request
                            .as_ref()
                            .and_then(|s| s.client_tab_id.as_deref())
                    });
                let explicit_preview_id = input
                    .preview_id
                    .as_deref()
                    .or_else(|| {
                        input
                            .sizing_request
                            .as_ref()
                            .and_then(|s| s.preview_id.as_deref())
                    });

                // Blocker A fix: Resolve "this size" strictly from explicit preview_id, explicit
                // sizing_request, OR the tab-scoped SizingPreviewRecord bound to `(owner, comparison_id,
                // settings_version, client_tab_id)`. NEVER quietly fall back to the minimum (9.53%)!
                let mut resolved_bound_preview: Option<SizingPreviewRecord> = None;
                let eff_sizing_req = if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets {
                    if let Some(pid) = explicit_preview_id {
                        let rec = lookup_sizing_preview_durable(
                            state,
                            owner_id,
                            pid,
                            existing_cmp_id.as_deref(),
                        )
                        .await
                        .ok_or_else(|| {
                            ApiError::not_found(format!(
                                "Preview '{pid}' was not found or has been evicted. Request a fresh preview before testing."
                            ))
                        })?;
                        if rec.expires_at <= Utc::now() {
                            return Err(ApiError::conflict(format!(
                                "Preview '{pid}' has expired. Re-preview before testing."
                            )));
                        }
                        if rec.settings_version != next_ver {
                            return Err(ApiError::conflict(format!(
                                "Preview '{pid}' was built on comparison settings v{}, but current settings are v{next_ver}. Re-preview before testing.",
                                rec.settings_version
                            )));
                        }
                        if !rec.confirmable {
                            return Err(ApiError::unprocessable(format!(
                                "Preview '{pid}' ({}) is not confirmable: {}",
                                rec.size_display,
                                rec.blocked_reason
                                    .as_deref()
                                    .unwrap_or("violates financial, step-grid, or account constraints")
                            )));
                        }
                        let mut sreq = rec.sizing_request.clone();
                        if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                            sreq.size_currency = rec.currency.clone();
                        }
                        resolved_bound_preview = Some(rec);
                        Some(sreq)
                    } else if let Some(sr) = input
                        .sizing_request
                        .clone()
                        .or_else(|| parsed.sizing_request.clone())
                    {
                        Some(sr)
                    } else if let Some(ref cid) = existing_cmp_id {
                        let tab_rec = state
                            .analysis_review_cache
                            .get_tab_preview(owner_id, cid, eff_tab_id)
                            .or_else(|| {
                                prev_view.as_ref().and_then(|pv| {
                                    pv.persisted_previews
                                        .iter()
                                        .rev()
                                        .find(|p| {
                                            p.owner_id == owner_id
                                                && p.client_tab_id.as_deref() == eff_tab_id
                                        })
                                        .cloned()
                                })
                            });
                        if let Some(rec) = tab_rec {
                            if rec.expires_at <= Utc::now() || rec.settings_version != next_ver {
                                let clar = ClarificationPrompt {
                                    question: if lang == "ja" {
                                        format!(
                                            "前回プレビューしたサイズ（{}）は条件更新（v{} → v{}）または有効期限切れのため無効になりました。最新の条件でサイズを再プレビューしてください（最小サイズへ自動フォールバックしていません）。",
                                            rec.size_display, rec.settings_version, next_ver
                                        )
                                    } else {
                                        format!(
                                            "Your previously previewed size ({}) is stale after settings updated (v{} → v{}) or expired. Re-preview the size under the active limits before testing (never silently falling back to the minimum).",
                                            rec.size_display, rec.settings_version, next_ver
                                        )
                                    },
                                    options: Vec::new(),
                                };
                                answer_md = clar.question.clone();
                                clarification_out = Some(clar);
                                return Ok::<(), ApiError>(());
                            }
                            if !rec.confirmable {
                                let msg = if lang == "ja" {
                                    format!(
                                        "選択中のプレビュー（{}）は実行条件を満たしていないためテストできません: {}（別のサイズへ自動変更していません）。",
                                        rec.size_display,
                                        rec.blocked_reason.as_deref().unwrap_or("制約不適合")
                                    )
                                } else {
                                    format!(
                                        "The active preview ({}) cannot be tested: {} (Nami will not substitute another size automatically).",
                                        rec.size_display,
                                        rec.blocked_reason
                                            .as_deref()
                                            .unwrap_or("fails financial, step-grid, or account constraints")
                                    )
                                };
                                answer_md = msg;
                                return Ok::<(), ApiError>(());
                            }
                            let mut sreq = rec.sizing_request.clone();
                            if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                                sreq.size_currency = rec.currency.clone();
                            }
                            resolved_bound_preview = Some(rec);
                            Some(sreq)
                        } else {
                            let clar = ClarificationPrompt {
                                question: if lang == "ja" {
                                    "このタブに選択済みのプレビューサイズがありません。テストしたい具体的なサイズを指定またはプレビューしてください（別タブの未保存選択や最小サイズへの自動フォールバックは行いません）。"
                                        .to_string()
                                } else {
                                    "No selected preview size is active in this tab for this comparison. Preview a specific size first (Nami will not copy another tab's unsaved selection or silently substitute the minimum)."
                                        .to_string()
                                },
                                options: Vec::new(),
                            };
                            answer_md = clar.question.clone();
                            clarification_out = Some(clar);
                            return Ok::<(), ApiError>(());
                        }
                    } else {
                        None
                    }
                } else if parsed.kind == AnalysisActionKind::FindFeasibleSize {
                    input
                        .sizing_request
                        .clone()
                        .or_else(|| parsed.sizing_request.clone())
                        .or_else(|| Some(PositionSizingRequest::default()))
                } else {
                    input.sizing_request.clone()
                };

                // Fast-path direct confirmation against an already-bound immutable preview when
                // `confirm_multi_market_test == true` (so confirming an SGD preview in JPY preserves
                // the EXACT preview_id/preview_digest and converts economics cleanly via pinned FX!).
                if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets
                    && input.confirm_multi_market_test
                {
                    if let Some(ref rec) = resolved_bound_preview {
                        if rec.confirmable {
                            let outcome = Box::pin(execute_multi_market_size_test(
                                state,
                                owner_id,
                                MultiMarketSizeTestInput {
                                    comparison_id: existing_cmp_id
                                        .clone()
                                        .or_else(|| Some(rec.comparison_id.clone())),
                                    preview_id: Some(rec.preview_id.clone()),
                                    preview_digest: Some(rec.preview_digest.clone()),
                                    expected_settings_version: Some(rec.settings_version),
                                    parent_run_ids: rec.parent_run_ids.clone(),
                                    proposed_weights: rec.proposed_weights.clone(),
                                    size_label: format!(
                                        "{} {} {}",
                                        if rec.direction == "add" { "Add" } else { "Trim" },
                                        rec.ticker,
                                        rec.size_display
                                    ),
                                    request_id: input.request_id.clone(),
                                    reporting_currency: Some(turn_disp_ccy.clone()),
                                    lang: lang.clone(),
                                },
                            ))
                            .await?;
                            op_kind = AnalysisOperationKind::Branch;
                            answer_md = outcome.summary_markdown;
                            preview_id_out = outcome.preview_id;
                            preview_digest_out = outcome.preview_digest;
                            predicted_vs_actual_out = outcome.predicted_vs_actual;
                            verification_status_out = Some(outcome.verification_status);
                            verification_summary_out = Some(outcome.verification_summary);
                            partial_failures_out = outcome.partial_failures;
                            original_comparison_id_out = outcome.original_comparison_id;
                            if let Some(new_cmp) = outcome.new_comparison {
                                facts = new_cmp.facts.clone();
                                let primary = new_cmp
                                    .holdings_chart
                                    .clone()
                                    .unwrap_or_else(|| new_cmp.chart.clone());
                                chart_out = Some(primary.clone());
                                charts_out = vec![primary];
                                comparison_out = Some(new_cmp);
                            }
                            if let Some(first_c) = outcome.created_runs.first() {
                                result_run = first_c.clone();
                            }
                            return Ok::<(), ApiError>(());
                        }
                    }
                }

                let mut cmp = compute_comparison_set(
                    &cmp_runs,
                    explicit_base_id.as_deref(),
                    explicit_targ_id.as_deref(),
                    &CompareRequestOptions {
                        display_currency: Some(turn_disp_ccy.clone()),
                        top_n: parsed.top_n,
                        ranking_mode: parsed
                            .ranking_mode
                            .clone()
                            .unwrap_or_else(|| "abs_delta".to_string()),
                        group_by: parsed
                            .group_by
                            .clone()
                            .unwrap_or_else(|| "holding".to_string()),
                        factor_method: parsed
                            .factor_method
                            .clone()
                            .unwrap_or_else(|| "direct".to_string()),
                        expand_other: parsed.expand_other,
                        swap: parsed.swap_comparison,
                        selected_mark_id: eff_selected_id.clone(),
                        existing_comparison_id: if parsed.swap_comparison {
                            None
                        } else {
                            existing_cmp_id.clone()
                        },
                        comparison_mode: parsed.comparison_mode.clone().or_else(|| {
                            prev_view.as_ref().and_then(|p| p.comparison_mode.clone())
                        }),
                        sort_metric: parsed
                            .sort_metric
                            .clone()
                            .or_else(|| prev_view.as_ref().and_then(|p| p.sort_metric.clone())),
                        asks_why_interaction: parsed.asks_why_interaction,
                        stale_or_missing_run_ids: stale_missing,
                        reference_run_id: prev_view
                            .as_ref()
                            .and_then(|p| p.reference_run_id.clone()),
                        threshold_rules: effective_rules.clone(),
                        limit_changes,
                        settings_version: next_ver,
                        previous_threshold_rules: next_prev_rules.clone(),
                        previous_settings_version: next_prev_ver,
                        is_preview: eff_is_preview,
                        source_comparison_id: if eff_is_preview {
                            prev_view.as_ref().map(|p| p.comparison_id.clone())
                        } else {
                            None
                        },
                        sizing_request: eff_sizing_req.clone(),
                        lang: lang.clone(),
                    },
                )?;

                // Register immutable server preview binding AND persist durably for restart recovery!
                if let Some(ref sreq) = eff_sizing_req {
                    if let Some(rec) = register_sizing_preview_from_comparison(
                        state,
                        owner_id,
                        &mut cmp,
                        &cmp_runs,
                        sreq,
                        next_ver,
                        eff_tab_id,
                    ) {
                        persist_sizing_preview_durable(state, owner_id, &rec).await;
                        preview_id_out = Some(rec.preview_id.clone());
                        preview_digest_out = Some(rec.preview_digest.clone());
                        resolved_bound_preview = Some(rec);
                    }
                }

                // Handle explicit "Test this size in all three markets": preview by default,
                // execute ONLY when `confirm_multi_market_test == true` using the exact bound preview!
                if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets {
                    if let Some(offer) = cmp
                        .position_sizing
                        .as_deref()
                        .and_then(|ps| ps.multi_market_test_offer.as_ref())
                        .filter(|o| o.confirmable)
                    {
                        if input.confirm_multi_market_test {
                            let parent_ids: Vec<String> = offer
                                .child_market_plans
                                .iter()
                                .map(|p| p.parent_run_id.clone())
                                .collect();
                            let outcome = Box::pin(execute_multi_market_size_test(
                                state,
                                owner_id,
                                MultiMarketSizeTestInput {
                                    comparison_id: existing_cmp_id.clone(),
                                    preview_id: offer.preview_id.clone().or_else(|| {
                                        resolved_bound_preview
                                            .as_ref()
                                            .map(|r| r.preview_id.clone())
                                    }),
                                    preview_digest: offer.preview_digest.clone().or_else(|| {
                                        resolved_bound_preview
                                            .as_ref()
                                            .map(|r| r.preview_digest.clone())
                                    }),
                                    expected_settings_version: Some(next_ver),
                                    parent_run_ids: parent_ids,
                                    proposed_weights: offer.proposed_weights.clone(),
                                    size_label: format!(
                                        "{} {} {}",
                                        if offer.direction.as_deref() == Some("add") {
                                            "Add"
                                        } else {
                                            "Trim"
                                        },
                                        offer.ticker,
                                        offer.size_display
                                    ),
                                    request_id: input.request_id.clone(),
                                    reporting_currency: Some(turn_disp_ccy.clone()),
                                    lang: lang.clone(),
                                },
                            ))
                            .await?;
                            op_kind = AnalysisOperationKind::Branch;
                            answer_md = outcome.summary_markdown;
                            preview_id_out = outcome.preview_id;
                            preview_digest_out = outcome.preview_digest;
                            predicted_vs_actual_out = outcome.predicted_vs_actual;
                            verification_status_out = Some(outcome.verification_status);
                            verification_summary_out = Some(outcome.verification_summary);
                            partial_failures_out = outcome.partial_failures;
                            original_comparison_id_out = outcome.original_comparison_id;
                            if let Some(new_cmp) = outcome.new_comparison {
                                facts = new_cmp.facts.clone();
                                let primary = new_cmp
                                    .holdings_chart
                                    .clone()
                                    .unwrap_or_else(|| new_cmp.chart.clone());
                                chart_out = Some(primary.clone());
                                charts_out = vec![primary];
                                comparison_out = Some(new_cmp);
                            }
                            if let Some(first_c) = outcome.created_runs.first() {
                                result_run = first_c.clone();
                            }
                            return Ok::<(), ApiError>(());
                        } else {
                            let plan_lines: Vec<String> = offer
                                .child_market_plans
                                .iter()
                                .map(|p| {
                                    format!(
                                        "- **{}** (parent `{}` · locks `[{}]` · date `{}`)",
                                        p.market_label,
                                        p.parent_run_id,
                                        p.preserved_locks.join(", "),
                                        p.effective_date.as_deref().unwrap_or("—")
                                    )
                                })
                                .collect();
                            let pid_label = offer.preview_id.as_deref().unwrap_or("—");
                            answer_md = if lang == "ja" {
                                format!(
                                    "**全市場テストのプレビュー（{} {}・未実行・$0・preview_id `{pid_label}`・元の比較 `{}` は変更しません）:**\n- 保有差分: `{}`\n{}\n\n実行するには「確認して全市場で実行」を選択するか `rerun_analysis(mode=\"test_size_across_markets\", preview_id=\"{pid_label}\")` を呼び出してください。",
                                    offer.ticker,
                                    offer.size_display,
                                    existing_cmp_id.as_deref().unwrap_or("—"),
                                    offer.position_diff_summary,
                                    plan_lines.join("\n")
                                )
                            } else {
                                format!(
                                    "**Preview — Test {} {} ({}) across {} markets (0 runs created yet, $0, preview_id `{pid_label}`, original comparison `{}` stays intact):**\n- Position diff: `{}`\n{}\n\nConfirm to run these child cases with preserved locks via `rerun_analysis(mode=\"test_size_across_markets\", preview_id=\"{pid_label}\")` or the button below.",
                                    offer.size_display,
                                    offer.ticker,
                                    offer.direction.as_deref().unwrap_or("trim"),
                                    offer.child_market_plans.len(),
                                    existing_cmp_id.as_deref().unwrap_or("—"),
                                    offer.position_diff_summary,
                                    plan_lines.join("\n")
                                )
                            };
                            facts = cmp.facts.clone();
                            let primary = cmp
                                .holdings_chart
                                .clone()
                                .unwrap_or_else(|| cmp.chart.clone());
                            chart_out = Some(primary.clone());
                            charts_out = vec![primary];
                            comparison_out = Some(Box::new(cmp));
                            return Ok::<(), ApiError>(());
                        }
                    } else {
                        let reason = cmp
                            .position_sizing
                            .as_deref()
                            .and_then(|ps| {
                                ps.selected_preview
                                    .as_ref()
                                    .and_then(|p| p.blocked_reason.clone())
                                    .or_else(|| Some(ps.headline.clone()))
                            })
                            .unwrap_or_else(|| {
                                "No confirmable preview size is available to test.".to_string()
                            });
                        answer_md = if lang == "ja" {
                            format!("このサイズは実行できません（0件作成）: {reason}")
                        } else {
                            format!("Cannot test this size (0 runs created): {reason}")
                        };
                        facts = cmp.facts.clone();
                        comparison_out = Some(Box::new(cmp));
                        return Ok::<(), ApiError>(());
                    }
                }

                // Separate immutable membership from editable settings:
                // - New comparison view (not preview) -> persist full view.
                // - Existing comparison view with non-preview limit mutation -> update ONLY editable
                //   limit settings (`threshold_rules`, `settings_version`, `previous_threshold_rules`),
                //   STRICTLY preserving original saved `run_ids`, `reference_run_id`, and hashes!
                // - Read-only follow-ups & previews -> NEVER overwrite saved view!
                if !eff_is_preview {
                    if let Some(mut saved_pv) = prev_view.clone() {
                        if rules_mutated {
                            saved_pv.threshold_rules = effective_rules;
                            saved_pv.settings_version = next_ver;
                            saved_pv.previous_threshold_rules = next_prev_rules;
                            saved_pv.previous_settings_version = next_prev_ver;
                            saved_pv.is_preview = false;
                            saved_pv.updated_at = Utc::now();
                            comparison_to_persist = Some(saved_pv);
                        }
                    } else if let Some(ref pv) = cmp.persisted_view {
                        comparison_to_persist = Some(pv.clone());
                    }
                }
                answer_md = cmp.summary_markdown.clone();
                facts = cmp.facts.clone();
                let mut out_charts = Vec::new();
                if parsed.group_by.as_deref() == Some("factor") {
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                } else {
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                }
                if out_charts.is_empty() {
                    out_charts.push(cmp.chart.clone());
                }
                chart_out = out_charts.first().cloned();
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            } else {
                answer_md = if lang == "ja" {
                    "比較するには少なくとも2つのストレス分岐ランが必要です。".to_string()
                } else {
                    "At least two stress branches are needed for side-by-side comparison."
                        .to_string()
                };
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ReviewAssumptions => {
            let diags = run_deterministic_diagnostics(&active_run);
            let ctx = build_redacted_review_context(&active_run, Some(prompt), &diags);
            let quote = estimate_review_cost(
                state.store.as_ref(),
                &state.config,
                &ctx,
                input.allow_search,
            )
            .await;
            cost_quote_out = Some(quote.clone());
            if input.allow_paid_review {
                let rev = Box::pin(execute_gemini_assumption_review(ExecuteReviewRequest {
                    run: &active_run,
                    focus_note: Some(prompt),
                    extra_locked_factors: &parsed.locked_factors,
                    allow_search: input.allow_search,
                    max_approved_cost_usd: input.max_approved_cost_usd,
                    review_cache: &state.analysis_review_cache,
                    store: state.store.clone(),
                    transport: state.gemini_transport.clone(),
                    config: &state.config,
                }))
                .await
                .map_err(map_run_error)?;
                actual_cost_usd = rev.actual_cost_usd;
                answer_md = format_review_markdown(&rev, &lang);
                // Persist review copy on a new metadata-attached child? Keep run immutable — attach to review_out & thread!
                // Also store in state's review cache keyed by run_id so "Run Gemini's alternative" finds it deterministically!
                state.remember_run_review(&active_run.run_id, rev.clone());
                review_out = Some(rev);
            } else {
                answer_md = format_deterministic_diagnostics_markdown(&diags, &quote, &lang);
            }
        }
        AnalysisActionKind::ReviewAndRerun => Box::pin(async {
            op_kind = AnalysisOperationKind::ReviewAndRerun;
            let (rev, child_opt, cmp_opt) = Box::pin(execute_review_and_rerun(
                state,
                owner_id,
                &active_run,
                Some(prompt),
                &parsed.locked_factors,
                input.allow_search,
                input.max_approved_cost_usd,
                Some(&turn_disp_ccy),
                &lang,
            ))
            .await?;
            actual_cost_usd = rev.actual_cost_usd;
            state.remember_run_review(&active_run.run_id, rev.clone());
            if let Some(child) = child_opt {
                // Check whether another portfolio variant exists in this thread so we honestly
                // explain that a new matched pair would be needed to compare across books under
                // this newly reviewed shock set (never overwriting the original 2×2 grid!).
                let th_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let other_port_run = th_runs.iter().find(|r| {
                    matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                        && !holdings_economically_equal(&r.holdings_weights, &child.holdings_weights)
                });
                let missing_pair_note = if let Some(other) = other_port_run {
                    if lang == "ja" {
                        format!(
                            "\n> *注記（マッチド比較）:* このレビュー代替案（`{}`）は元の2×2グリッドを上書きせず独立した分岐として保存しました。別のポートフォリオ構成（**{}**、`{}`）とこの新ショック前提で並べて比較するには、対応する1件の欠損ケースを追加実行する必要があります（$0）。\n",
                            child.run_id, other.branch_label, other.run_id
                        )
                    } else {
                        format!(
                            "\n> *Matched-pair note:* This reviewed alternative (`{}`) is saved as a separate labeled branch without replacing your original comparison grid. Because another portfolio version (**{}**, `{}`) exists in this thread, a new matched pair under these reviewed shocks is currently missing and can be run separately ($0, zero AI).\n",
                            child.run_id, other.branch_label, other.run_id
                        )
                    }
                } else {
                    String::new()
                };
                result_run = child.clone();
                assumption_diff = child.assumption_diff.clone();
                if let Some(cmp) = cmp_opt {
                    if let Some(ref pv) = cmp.persisted_view {
                        upsert_thread_comparison(&mut thread, pv.clone());
                    }
                    answer_md = format!(
                        "{}\n\n### One-Step Rerun Outcome (`{}`)\n{}{missing_pair_note}",
                        format_review_markdown(&rev, &lang),
                        child.run_id,
                        cmp.summary_markdown
                    );
                    facts = cmp.facts.clone();
                    let mut out_charts = Vec::new();
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                }
            } else {
                answer_md = format!(
                    "{}\n\n*No permissible alternative patch existed under the active locks; original run `{}` preserved untouched (exact $0 replay available).*",
                    format_review_markdown(&rev, &lang),
                    active_run.run_id
                );
            }
            review_out = Some(rev);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::RunOptimization | AnalysisActionKind::RelaxOptimizationHypothetical => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let goal = match parsed.goal.as_deref().unwrap_or("min_volatility") {
                "stress_hardened" => OptimizationGoal::StressHardened,
                "risk_parity" => OptimizationGoal::RiskParity,
                "max_sharpe" => OptimizationGoal::MaxSharpe,
                "track_benchmark" => OptimizationGoal::TrackBenchmark,
                "factor_target" => OptimizationGoal::FactorTarget,
                _ => OptimizationGoal::MinVolatility,
            };
            let req_to = parsed.max_turnover.or(Some(0.10));
            let req_mw = parsed.max_weight.or(Some(0.25));
            let opt_req = PortfolioOptimizeRequest {
                saved_portfolio_id: active_run.selector.portfolio_id.clone(),
                group_id: active_run.selector.group_id.clone(),
                dynamic_group_id: active_run.selector.dynamic_group_id.clone(),
                portfolio_ids: active_run.selector.portfolio_ids.clone(),
                tag_filter: active_run.selector.tag_filter.clone(),
                position_ids: active_run.selector.position_ids.clone(),
                snapshot_id: active_run.selector.snapshot_id.clone(),
                include_proxies: Some(true),
                privacy_mode: Some(true),
                portfolio_key: None,
                portfolio_holdings: if active_run.selector.portfolio_id.is_none()
                    && active_run.selector.group_id.is_none()
                    && active_run.selector.portfolio_ids.is_empty()
                {
                    Some(active_run.holdings_weights.clone())
                } else {
                    None
                },
                portfolio_name: Some(active_run.scope_label.clone()),
                benchmark: active_run.benchmark_ticker.clone(),
                portfolio_nav: active_run.nav_reporting,
                reporting_currency: Some(active_run.reporting_currency.clone()),
                share_rounding_mode: Some(ShareRoundingMode::Integer),
                household_constraints: None,
                as_of_date: active_run.requested_as_of_date.clone(),
                goal,
                book_mode: OptimizationBookMode::LongOnly,
                candidate_tickers: Vec::new(),
                max_weight: req_mw,
                min_weight: None,
                max_gross_exposure: None,
                max_turnover: req_to,
                min_position_weight: 0.0,
                transaction_cost_bps: 0.0,
                risk_aversion: None,
                factor_bounds: IndexMap::new(),
                ticker_bounds: IndexMap::new(),
                locked_tickers: Vec::new(),
                excluded_tickers: Vec::new(),
                max_stress_loss: None,
                stress_scenario_keys: Vec::new(),
                custom_stress_shocks: None,
                views: Vec::new(),
                include_frontier: true,
            };

            let opt_res = Box::pin(run_wealth_optimization_sync(state, &opt_req)).await?;
            let mut final_res = opt_res.clone();
            let mut md_lines = Vec::new();
            if !opt_res.feasible {
                let min_to = opt_res.min_required_turnover.unwrap_or(0.0);
                let sug_to = opt_res
                    .suggested_min_turnover
                    .unwrap_or_else(|| nami_math::ceil_pct_2dp(min_to) / 100.0);
                md_lines.push(format!(
                    "**Requested optimization (`{:?}`, max_weight {:.1}%, max_turnover {:.2}%) is PROVEN INFEASIBLE.**",
                    goal,
                    req_mw.unwrap_or(0.25) * 100.0,
                    req_to.unwrap_or(0.10) * 100.0
                ));
                md_lines.push(format!(
                    "- **Why infeasible:** The {:.1}% single-name cap requires at least **{:.2}%** one-way turnover (suggested ceiling-rounded minimum cap: **{:.2}%**, gap **+{:.2} pp**).",
                    req_mw.unwrap_or(0.25) * 100.0,
                    min_to * 100.0,
                    sug_to * 100.0,
                    (min_to - req_to.unwrap_or(0.0)).max(0.0) * 100.0
                ));
                if parsed.kind == AnalysisActionKind::RelaxOptimizationHypothetical {
                    let mut relaxed_req = opt_req;
                    relaxed_req.max_turnover = Some(sug_to);
                    let mut relaxed =
                        Box::pin(run_wealth_optimization_sync(state, &relaxed_req)).await?;
                    relaxed.is_relaxed_illustration = Some(true);
                    relaxed.trade_ready = Some(false);
                    let rounded_ok = relaxed
                        .executable_plan
                        .as_ref()
                        .and_then(|p| p.rounded_feasible);
                    md_lines.push(format!(
                        "- **Hypothetical Relaxation Only (NOT trade-ready, cap raised to {:.2}%):** continuous feasible = `{}`, annualized vol **{:.2}% → {:.2}%**, achieved turnover **{:.2}%**.",
                        sug_to * 100.0,
                        relaxed.feasible,
                        relaxed.current.annualized_vol * 100.0,
                        relaxed.optimized.annualized_vol * 100.0,
                        relaxed.turnover_one_way * 100.0,
                    ));
                    if rounded_ok == Some(false) {
                        md_lines.push(
                            "- **Rounded Plan Comparison:** Continuous target is valid, but **integer-share / per-account funding rounding is BLOCKED** (original book remains unchanged; trade export blocked).".to_string(),
                        );
                    } else if let Some(ref plan) = relaxed.executable_plan {
                        md_lines.push(format!(
                            "- **Rounded Plan Comparison:** {} trades, rounded turnover {:.2}%, residual cash {} (labeled hypothetical illustration only because cap was relaxed).",
                            plan.trade_count,
                            plan.rounded_turnover_one_way.unwrap_or(relaxed.turnover_one_way) * 100.0,
                            format_money(plan.residual_cash_reporting, &plan.reporting_currency)
                        ));
                    }
                    final_res = relaxed;
                }
            } else {
                md_lines.push(format!(
                    "**Optimization feasible (`{}`):** Ann. vol **{:.2}% → {:.2}%**, achieved one-way turnover **{:.2}%** (cap {:.2}%), trade_ready = `{}`.",
                    opt_res.solver_status,
                    opt_res.current.annualized_vol * 100.0,
                    opt_res.optimized.annualized_vol * 100.0,
                    opt_res.turnover_one_way * 100.0,
                    req_to.unwrap_or(1.0) * 100.0,
                    opt_res.trade_ready.unwrap_or(false)
                ));
            }

            let opt_run_id = make_opaque_id("anrun", &format!("{}:opt", active_run.run_id));
            let mut opt_child = AnalysisRunRecord {
                run_id: opt_run_id,
                analysis_id: active_run.analysis_id.clone(),
                parent_run_id: Some(active_run.run_id.clone()),
                owner_id: owner_id.to_string(),
                branch_label: if final_res.is_relaxed_illustration == Some(true) {
                    "Hypothetical Relaxation Only".to_string()
                } else {
                    format!("Optimize ({goal:?})")
                },
                operation_kind: AnalysisOperationKind::Branch,
                analysis_kind: AnalysisKind::Optimization,
                scope_label: active_run.scope_label.clone(),
                selector: active_run.selector.clone(),
                resolved_positions: active_run.resolved_positions.clone(),
                holdings_weights: active_run.holdings_weights.clone(),
                holdings_basis: active_run.holdings_basis.clone(),
                nav_reporting: final_res.portfolio_nav.or(active_run.nav_reporting),
                reporting_currency: final_res
                    .reporting_currency
                    .clone()
                    .unwrap_or_else(|| active_run.reporting_currency.clone()),
                fx_rates_to_reporting: active_run.fx_rates_to_reporting.clone(),
                fx_snapshot: active_run.fx_snapshot.clone(),
                request_id: input.request_id.clone(),
                request_fingerprint: None,
                data_complete: active_run.data_complete,
                excluded_balance_count: active_run.excluded_balance_count,
                requested_as_of_date: active_run.requested_as_of_date.clone(),
                effective_pricing_date: active_run.effective_pricing_date.clone(),
                effective_fx_date: active_run.effective_fx_date.clone(),
                effective_factor_date: Some(final_res.as_of.clone()),
                effective_factor_observation_end: Some(final_res.as_of.clone()),
                completion_enabled: Some(false),
                horizon_label: "Annualized".to_string(),
                benchmark_ticker: final_res.benchmark_ticker.clone(),
                factor_shocks: IndexMap::new(),
                factor_units: IndexMap::new(),
                locked_factors: Vec::new(),
                assumptions_summary: md_lines.clone(),
                assumption_diff: Vec::new(),
                model_version: NAMI_ENGINE_VERSION.to_string(),
                seed: None,
                sampler_version: None,
                seed_exact: true,
                cache_key: None,
                input_pin_hash: compute_input_pin_hash(
                    &active_run.holdings_weights,
                    &IndexMap::new(),
                    active_run.effective_pricing_date.as_deref(),
                    Some(&final_res.as_of),
                    &active_run.reporting_currency,
                    AnalysisKind::Optimization,
                ),
                run_manifest: final_res.run_manifest.clone(),
                coverage: active_run.coverage.clone(),
                warnings: final_res.warnings.clone(),
                payload: serde_json::to_value(&final_res).unwrap_or(Value::Null),
                default_chart_id: None,
                charts: Vec::new(),
                reviews: Vec::new(),
                created_at: Utc::now(),
                expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
            };
            let fr_chart = build_chart_spec_for_run(
                &opt_child,
                AnalysisChartType::RiskTurnoverFrontier,
                None,
                None,
                None,
                None,
                &lang,
                &[],
            );
            opt_child.default_chart_id = Some(fr_chart.chart_id.clone());
            opt_child.charts = vec![fr_chart.clone()];
            save_and_cache_run(state, &opt_child).await?;
            answer_md = md_lines.join("\n");
            result_run = opt_child;
            chart_out = Some(fr_chart);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ReplayExact => {
            op_kind = AnalysisOperationKind::Replay;
            let (replayed, replay_md, _ver) =
                Box::pin(replay_analysis_run(state, owner_id, &active_run)).await?;
            answer_md = replay_md;
            result_run = replayed.clone();
            chart_out = replayed.charts.first().cloned();
        }
        AnalysisActionKind::RefreshRun => {
            op_kind = AnalysisOperationKind::Refresh;
            let (refreshed, diff) =
                Box::pin(refresh_analysis_run(state, owner_id, &active_run, &lang)).await?;
            assumption_diff = diff;
            answer_md = format!(
                "Explicitly refreshed pinned run `{}` to latest market data (`{}`), creating immutable child `{}`.",
                active_run.run_id,
                refreshed.effective_pricing_date.as_deref().unwrap_or("latest"),
                refreshed.run_id
            );
            result_run = refreshed.clone();
            chart_out = refreshed.charts.first().cloned();
        }
    }

    // Persist thread turn and active pointers atomically so concurrent child-run registrations
    // (from branch/heatmap/complete_matrix_cell) are never clobbered and never trigger a
    // self-inflicted optimistic-concurrency conflict.
    let turn = AnalysisTurn {
        turn_id: make_opaque_id("turn", prompt),
        at: Utc::now(),
        prompt: prompt.to_string(),
        language: lang.clone(),
        action_kind: parsed.kind,
        run_id: result_run.run_id.clone(),
        chart_id: chart_out.as_ref().map(|c| c.chart_id.clone()),
        answer_markdown: answer_md.clone(),
        facts: facts.clone(),
        assumption_diff: assumption_diff.clone(),
        clarification: clarification_out.clone(),
        cost_usd: actual_cost_usd,
        client_surface: surface,
    };
    let result_rid = result_run.run_id.clone();
    let next_chart_id = chart_out.as_ref().map(|c| c.chart_id.clone());
    let next_currency = thread.active_currency.clone();
    let local_comparisons = thread.comparisons.clone();
    let turn_clone = turn.clone();
    let cmp_persist_clone = comparison_to_persist.clone();
    let saved_thread = match mutate_thread_atomic(state, owner_id, &thread.analysis_id, |th| {
        if !th.run_ids.contains(&result_rid) {
            th.run_ids.push(result_rid.clone());
        }
        th.active_run_id = result_rid.clone();
        if let Some(ref cid) = next_chart_id {
            th.active_chart_id = Some(cid.clone());
        }
        th.active_currency = next_currency.clone();
        if let Some(ref pv) = cmp_persist_clone {
            upsert_thread_comparison(th, pv.clone());
        } else {
            for pv in &local_comparisons {
                if !th
                    .comparisons
                    .iter()
                    .any(|e| e.comparison_id == pv.comparison_id)
                {
                    upsert_thread_comparison(th, pv.clone());
                }
            }
        }
        th.turns.push(turn_clone.clone());
        if th.turns.len() > 80 {
            let drop_n = th.turns.len() - 80;
            th.turns.drain(0..drop_n);
        }
    })
    .await?
    {
        Some(st) => st,
        None => {
            if !thread.run_ids.contains(&result_rid) {
                thread.run_ids.push(result_rid);
            }
            thread.active_run_id = result_run.run_id.clone();
            if let Some(ref c) = chart_out {
                thread.active_chart_id = Some(c.chart_id.clone());
            }
            thread.turns.push(turn);
            if thread.turns.len() > 80 {
                let drop_n = thread.turns.len() - 80;
                thread.turns.drain(0..drop_n);
            }
            state
                .store
                .save_analysis_thread(&thread, None)
                .await
                .map_err(map_store_error)?
        }
    };

    if charts_out.is_empty() {
        if let Some(ref c) = chart_out {
            charts_out.push(c.clone());
        }
    }
    let chart_id = chart_out
        .as_ref()
        .map(|c| c.chart_id.clone())
        .or_else(|| result_run.default_chart_id.clone());
    let comparison_id = comparison_out
        .as_ref()
        .and_then(|c| c.comparison_id.clone());
    let deep_link_path = comparison_out
        .as_ref()
        .and_then(|c| c.deep_link_path.clone())
        .unwrap_or_else(|| match &chart_id {
            Some(cid) => format!(
                "/?analysis={}&run={}&chart={}",
                saved_thread.analysis_id, result_run.run_id, cid
            ),
            None => format!(
                "/?analysis={}&run={}",
                saved_thread.analysis_id, result_run.run_id
            ),
        });

    Ok(AskAnalysisResponse {
        analysis_id: saved_thread.analysis_id,
        run_id: result_run.run_id,
        parent_run_id: result_run.parent_run_id,
        chart_id,
        comparison_id,
        thread_version: saved_thread.version,
        operation_kind: op_kind,
        action: parsed,
        answer_markdown: answer_md,
        facts,
        assumption_diff,
        chart: chart_out,
        charts: charts_out,
        selection_context: resolved_selection_ctx,
        fx_snapshot: result_run.fx_snapshot,
        scope_label: Some(result_run.scope_label),
        reporting_currency: Some(saved_thread.active_currency),
        input_pin_hash: Some(result_run.input_pin_hash),
        data_complete: result_run.data_complete,
        review: review_out,
        comparison: comparison_out,
        preview_id: preview_id_out,
        preview_digest: preview_digest_out,
        predicted_vs_actual: predicted_vs_actual_out,
        verification_status: verification_status_out,
        verification_summary: verification_summary_out,
        partial_failures: partial_failures_out,
        original_comparison_id: original_comparison_id_out,
        clarification: clarification_out,
        cost_quote: cost_quote_out,
        actual_cost_usd,
        deep_link_path,
        warnings: result_run.warnings,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}

/// Honest $0 replay verification of pinned inputs/seed without calling Gemini.
/// Recomputes both `Stress` and `WhatIf` runs, gates strictly on numerical tolerance AND
/// input identity (factor date + input pin hash), never substitutes 0.0 for missing P&L,
/// and never labels stored-only retrieval as "Exact".
pub async fn replay_analysis_run(
    state: &AppState,
    _owner_id: &str,
    run: &AnalysisRunRecord,
) -> std::result::Result<(AnalysisRunRecord, String, ReplayVerificationResult), ApiError> {
    const EXACT_TOL: f64 = 1e-12;
    const WITHIN_TOL: f64 = 1e-6;

    let is_recomputable = matches!(
        run.analysis_kind,
        AnalysisKind::Stress | AnalysisKind::WhatIf
    );
    if !is_recomputable {
        let seed_note = if !run.seed_exact {
            " Legacy lossy seed cannot prove exact replay."
        } else {
            ""
        };
        let reason = format!(
            "Stored immutable {:?} snapshot retrieved without engine recomputation (pin hash `{}`).{seed_note}",
            run.analysis_kind, run.input_pin_hash
        );
        let ver = ReplayVerificationResult {
            status: "stored_only".to_string(),
            recomputed: false,
            stored_pnl_pct: run
                .payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite()),
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Stored-only replay ($0, not recomputed): {reason}"),
            ver,
        ));
    }

    if run.holdings_weights.is_empty() || run.factor_shocks.is_empty() {
        let reason =
            "Missing holdings_weights or factor_shocks; deterministic recomputation unavailable."
                .to_string();
        let ver = ReplayVerificationResult {
            status: "unavailable_inputs".to_string(),
            recomputed: false,
            stored_pnl_pct: None,
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Replay unavailable ($0): {reason}"),
            ver,
        ));
    }

    let Some(stored_pnl) = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    else {
        let reason = "Stored run is missing finite portfolio_pnl.total_pnl; cannot verify replay without substituting zero.".to_string();
        let ver = ReplayVerificationResult {
            status: "unavailable_inputs".to_string(),
            recomputed: false,
            stored_pnl_pct: None,
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Replay unavailable ($0): {reason}"),
            ver,
        ));
    };

    let pf = Portfolio::new(
        &run.run_id,
        &run.scope_label,
        run.holdings_weights.clone(),
        run.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;

    let pinned_date = run
        .requested_as_of_date
        .as_deref()
        .or(run.effective_pricing_date.as_deref())
        .or(run.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = match evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &run.factor_shocks,
        None,
        run.completion_enabled.unwrap_or(false),
        4.0,
        pinned_date,
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            let reason = format!("Engine recomputation could not load pinned market inputs: {e}");
            let ver = ReplayVerificationResult {
                status: "unavailable_inputs".to_string(),
                recomputed: false,
                stored_pnl_pct: Some(stored_pnl),
                replayed_pnl_pct: None,
                abs_diff_pct: None,
                max_ticker_diff_pct: None,
                tolerance_pct: WITHIN_TOL,
                input_hash_matched: None,
                factor_date_stored: run.effective_factor_date.clone(),
                factor_date_replayed: None,
                reason: reason.clone(),
            };
            return Ok((
                run.clone(),
                format!("Replay unavailable ($0): {reason}"),
                ver,
            ));
        }
    };

    let abs_diff = (outcome.pnl.total_pnl - stored_pnl).abs();
    let stored_by_tk = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("by_ticker_total"))
        .and_then(Value::as_object);
    let mut max_tk_diff = 0.0_f64;
    if let Some(map) = stored_by_tk {
        for (tk, &rec_v) in &outcome.pnl.by_ticker_total {
            if let Some(st_v) = map.get(tk).and_then(Value::as_f64) {
                max_tk_diff = max_tk_diff.max((rec_v - st_v).abs());
            } else if rec_v.abs() > EXACT_TOL {
                max_tk_diff = max_tk_diff.max(rec_v.abs());
            }
        }
        for (tk, val) in map {
            if let Some(st_v) = val.as_f64() {
                if !outcome.pnl.by_ticker_total.contains_key(tk) && st_v.abs() > EXACT_TOL {
                    max_tk_diff = max_tk_diff.max(st_v.abs());
                }
            }
        }
    }

    let recomputed_pin_hash = compute_input_pin_hash(
        &run.holdings_weights,
        &run.factor_shocks,
        run.effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &run.reporting_currency,
        run.analysis_kind,
    );
    let factor_date_matches =
        run.effective_factor_date.as_deref() == Some(outcome.factor_date.as_str());
    let input_hash_matches = recomputed_pin_hash == run.input_pin_hash;

    let (status, reason) = if !factor_date_matches || !input_hash_matches {
        (
            "mismatch",
            format!(
                "Input identity mismatch on `{}`: stored factor_date={:?} hash=`{}` vs recomputed factor_date=`{}` hash=`{}` (P&L diff {:.2e}; a matching number alone does not verify input identity).",
                run.run_id,
                run.effective_factor_date,
                run.input_pin_hash,
                outcome.factor_date,
                recomputed_pin_hash,
                abs_diff
            ),
        )
    } else if abs_diff <= EXACT_TOL && max_tk_diff <= EXACT_TOL {
        (
            "verified_recomputation",
            format!(
                "Verified $0 recomputation of `{}` ({:?}): recomputed P&L {:.6}% vs stored {:.6}% (diff {:.2e}, max holding diff {:.2e}, factor date `{}`, pin hash `{}`).",
                run.run_id,
                run.analysis_kind,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                outcome.factor_date,
                run.input_pin_hash
            ),
        )
    } else if abs_diff <= WITHIN_TOL && max_tk_diff <= WITHIN_TOL {
        (
            "within_tolerance",
            format!(
                "Recomputed `{}` within tolerance ({WITHIN_TOL:.0e}): recomputed P&L {:.6}% vs stored {:.6}% (diff {:.2e}, max holding diff {:.2e}, factor date `{}`, pin hash `{}`).",
                run.run_id,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                outcome.factor_date,
                run.input_pin_hash
            ),
        )
    } else {
        (
            "mismatch",
            format!(
                "Replay MISMATCH on `{}`: recomputed P&L {:.6}% vs stored {:.6}% (abs diff {:.2e}, max holding diff {:.2e}, tolerance {:.0e}).",
                run.run_id,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                WITHIN_TOL
            ),
        )
    };

    let ver = ReplayVerificationResult {
        status: status.to_string(),
        recomputed: true,
        stored_pnl_pct: Some(stored_pnl),
        replayed_pnl_pct: Some(outcome.pnl.total_pnl),
        abs_diff_pct: Some(abs_diff),
        max_ticker_diff_pct: Some(max_tk_diff),
        tolerance_pct: WITHIN_TOL,
        input_hash_matched: Some(input_hash_matches),
        factor_date_stored: run.effective_factor_date.clone(),
        factor_date_replayed: Some(outcome.factor_date),
        reason: reason.clone(),
    };
    Ok((run.clone(), reason, ver))
}

/// Explicitly refresh prices/dates on a pinned run into a new immutable child branch.
pub async fn refresh_analysis_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    let latest = latest_market_date();
    let mut refreshed = Box::pin(create_analysis_run(
        state,
        owner_id,
        CreateAnalysisRunInput {
            analysis_id: Some(parent.analysis_id.clone()),
            selector: if parent.selector.portfolio_id.is_some()
                || parent.selector.group_id.is_some()
                || !parent.selector.portfolio_ids.is_empty()
            {
                let mut s = parent.selector.clone();
                s.as_of_date = Some(latest);
                Some(s)
            } else {
                None
            },
            portfolio_holdings: if parent.selector.portfolio_id.is_none()
                && parent.selector.group_id.is_none()
                && parent.selector.portfolio_ids.is_empty()
            {
                Some(parent.holdings_weights.clone())
            } else {
                None
            },
            portfolio_name: Some(parent.scope_label.clone()),
            portfolio_nav: parent.nav_reporting,
            reporting_currency: Some(parent.reporting_currency.clone()),
            as_of_date: Some(latest),
            scenario_key: None,
            scenario_text: None,
            factor_shocks: Some(parent.factor_shocks.clone()),
            locked_factors: parent.locked_factors.clone(),
            analysis_kind: Some(parent.analysis_kind),
            branch_label: Some(format!("Refreshed ({})", latest.format("%Y-%m-%d"))),
            language: Some(lang.to_string()),
            benchmark: parent.benchmark_ticker.clone(),
        },
    ))
    .await?;
    refreshed.parent_run_id = Some(parent.run_id.clone());
    refreshed.operation_kind = AnalysisOperationKind::Refresh;
    save_and_cache_run(state, &refreshed).await?;

    let diff = vec![AssumptionDiffRow {
        key: "effective_pricing_date".to_string(),
        label: "Pricing close date".to_string(),
        unit: "date".to_string(),
        before: None,
        after: None,
        delta: None,
        before_display: parent
            .effective_pricing_date
            .clone()
            .unwrap_or_else(|| "n/a".to_string()),
        after_display: refreshed
            .effective_pricing_date
            .clone()
            .unwrap_or_else(|| latest.format("%Y-%m-%d").to_string()),
        locked: false,
        source: "explicit_refresh".to_string(),
    }];
    Ok((refreshed, diff))
}

/// Bounded 1-step "Check and rerun": max 1 Gemini review + max 1 engine rerun on a child branch.
#[allow(clippy::too_many_arguments)]
pub async fn execute_review_and_rerun(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    focus_note: Option<&str>,
    extra_locks: &[String],
    allow_search: bool,
    max_approved_cost_usd: Option<f64>,
    display_currency: Option<&str>,
    lang: &str,
) -> std::result::Result<
    (
        AnalysisReviewRecord,
        Option<AnalysisRunRecord>,
        Option<AnalysisComparisonResponse>,
    ),
    ApiError,
> {
    let rev = Box::pin(execute_gemini_assumption_review(ExecuteReviewRequest {
        run: parent,
        focus_note,
        extra_locked_factors: extra_locks,
        allow_search,
        max_approved_cost_usd,
        review_cache: &state.analysis_review_cache,
        store: state.store.clone(),
        transport: state.gemini_transport.clone(),
        config: &state.config,
    }))
    .await
    .map_err(map_run_error)?;

    if rev.has_defensible_alternative {
        if let Some(ref patch) = rev.suggested_patch {
            if !patch.factor_overrides.is_empty() {
                let (child, _diff) = Box::pin(branch_stress_run(
                    state,
                    owner_id,
                    parent,
                    &patch.factor_overrides,
                    &IndexMap::new(),
                    &patch.preserved_locks,
                    false,
                    format!("Reviewed ({})", patch.label),
                    AnalysisOperationKind::ReviewAndRerun,
                    lang,
                ))
                .await?;
                let eff_ccy = display_currency.or(Some(parent.reporting_currency.as_str()));
                let cmp =
                    compare_analysis_runs_impl(&[parent.clone(), child.clone()], eff_ccy, lang)?;
                return Ok((rev, Some(child), Some(cmp)));
            }
        }
    }
    Ok((rev, None, None))
}

pub fn format_deterministic_diagnostics_markdown(
    diags: &[nami_core::analysis::DeterministicDiagnostic],
    quote: &AnalysisCostQuote,
    lang: &str,
) -> String {
    let mut md = String::new();
    if lang == "ja" {
        md.push_str("### ローカル決定論チェック（$0 · AI呼び出しなし）\n");
    } else {
        md.push_str("### Local Deterministic Diagnostics ($0 · Zero AI calls)\n");
    }
    if diags.is_empty() {
        md.push_str("- No structural unit, sign, or overlap anomalies detected.\n");
    } else {
        for d in diags {
            md.push_str(&format!(
                "- **[{}] {}:** {}\n",
                d.severity, d.title, d.detail
            ));
        }
    }
    md.push_str(&format!(
        "\n**Optional Paid Gemini Review Quote:** est. `${:.4}` (max `${:.4}`), daily remaining `${:.2}/${:.2}`, search `{}` — {}.\n",
        quote.estimated_cost_usd,
        quote.max_cost_usd,
        quote.daily_remaining_usd,
        quote.daily_cap_usd,
        if quote.search_enabled { "ON" } else { "OFF" },
        if quote.can_proceed {
            "ready for explicit confirmation".to_string()
        } else {
            quote
                .block_reason
                .clone()
                .unwrap_or_else(|| "blocked".to_string())
        }
    ));
    md
}

pub fn format_review_markdown(rev: &AnalysisReviewRecord, lang: &str) -> String {
    let mut md = String::new();
    if lang == "ja" {
        md.push_str(&format!(
            "### Gemini 前提レビュー（基準日 `{}` · 検索 {} · コスト `${:.4}`{}）\n",
            rev.as_of_date,
            if rev.search_used { "ON" } else { "OFF" },
            rev.actual_cost_usd,
            if rev.deduplicated {
                " · 重複排除済"
            } else {
                ""
            }
        ));
    } else {
        md.push_str(&format!(
            "### Gemini Assumption Review (as-of `{}` · search {} · spend `${:.4}`{})\n",
            rev.as_of_date,
            if rev.search_used { "ON" } else { "OFF" },
            rev.actual_cost_usd,
            if rev.deduplicated {
                " · deduplicated"
            } else {
                ""
            }
        ));
    }
    if !rev.observed_facts.is_empty() {
        md.push_str("\n**Observed Facts:**\n");
        for x in &rev.observed_facts {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.calculated_values.is_empty() {
        md.push_str("\n**Calculated Inputs:**\n");
        for x in &rev.calculated_values {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.model_judgments.is_empty() {
        md.push_str("\n**Model Judgments:**\n");
        for x in &rev.model_judgments {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.issues.is_empty() {
        md.push_str("\n**Issues & Correlations Challenged:**\n");
        for i in &rev.issues {
            md.push_str(&format!(
                "- **[{}] {}:** {}\n",
                i.severity, i.title, i.detail
            ));
        }
    }
    if let Some(ref patch) = rev.suggested_patch {
        md.push_str(&format!(
            "\n**Validated Proposed Alternative — {}:** {}\n",
            patch.label, patch.summary
        ));
        for ch in &patch.changes {
            md.push_str(&format!(
                "- `{}`: {} → {} — {}\n",
                ch.factor,
                format_factor_val(&ch.factor, ch.current_shock),
                format_factor_val(&ch.factor, ch.proposed_shock),
                ch.rationale
            ));
        }
        if !patch.preserved_locks.is_empty() {
            md.push_str(&format!(
                "- **Preserved User Locks:** {}\n",
                patch.preserved_locks.join(", ")
            ));
        }
    } else if let Some(ref reason) = rev.no_alternative_reason {
        md.push_str(&format!(
            "\n**Alternative Patch:** None proposed — {reason}\n"
        ));
    }
    md
}

fn parse_note_f64_service(notes: &str, prefix: &str) -> Option<f64> {
    let pos = notes.find(prefix)?;
    let tail = &notes[pos + prefix.len()..];
    let tok: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    tok.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Read-only inspection of per-account holdings, locked/unlocked shares, post-fee cash/NAV,
/// and optional feasibility check for an additional hypothetical trim (creates 0 runs, $0).
fn build_account_inventory_answer(
    run: &AnalysisRunRecord,
    requested_ticker: Option<&str>,
    extra_trim_shares: Option<f64>,
    disp_ccy: &str,
    lang: &str,
) -> (String, Vec<TraceableFact>) {
    let prov = run.sizing_provenance();
    let target_ticker = requested_ticker
        .map(|s| s.trim().to_ascii_uppercase())
        .or_else(|| {
            prov.as_ref()
                .map(|p| p.ticker.clone())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            run.resolved_positions
                .iter()
                .find(|p| {
                    !matches!(p.input_mode, PositionInputMode::MonetaryBalance)
                        && !p.asset_class.is_cash_like()
                })
                .map(|p| p.ticker.clone())
        })
        .unwrap_or_else(|| "Holding".to_string());

    struct AcctInvRow {
        label: String,
        before: Option<f64>,
        delta: Option<f64>,
        ending: f64,
        locked: f64,
        unlocked: f64,
        step: f64,
    }

    let mut rows: Vec<AcctInvRow> = Vec::new();
    let pos_matches: Vec<&PositionRecord> = run
        .resolved_positions
        .iter()
        .filter(|p| {
            p.ticker.eq_ignore_ascii_case(&target_ticker)
                && !matches!(
                    p.input_mode,
                    PositionInputMode::Weight | PositionInputMode::MonetaryBalance
                )
        })
        .collect();

    if !pos_matches.is_empty() {
        for p in pos_matches {
            let lbl = p
                .account
                .clone()
                .or_else(|| p.brokerage.clone())
                .unwrap_or_else(|| p.position_id.clone());
            let ending = p.quantity.max(0.0);
            let leg_opt = prov.as_ref().and_then(|pr| {
                pr.account_legs.iter().find(|l| {
                    l.account_label.eq_ignore_ascii_case(&lbl)
                        || l.account_id.eq_ignore_ascii_case(&lbl)
                })
            });
            let locked = parse_note_f64_service(&p.notes, "locked_shares=")
                .or_else(|| leg_opt.map(|l| l.locked_shares))
                .unwrap_or(0.0)
                .clamp(0.0, ending);
            let step = parse_note_f64_service(&p.notes, "step_shares=")
                .or_else(|| leg_opt.map(|l| l.step_shares))
                .unwrap_or(1.0)
                .max(1e-6);
            rows.push(AcctInvRow {
                label: lbl,
                before: leg_opt.map(|l| l.starting_shares),
                delta: leg_opt.map(|l| l.delta_shares),
                ending,
                locked,
                unlocked: (ending - locked).max(0.0),
                step,
            });
        }
    } else if let Some(ref pr) = prov {
        for l in &pr.account_legs {
            let ending = l.ending_shares.max(0.0);
            let locked = l.locked_shares.clamp(0.0, ending);
            rows.push(AcctInvRow {
                label: l.account_label.clone(),
                before: Some(l.starting_shares),
                delta: Some(l.delta_shares),
                ending,
                locked,
                unlocked: (ending - locked).max(0.0),
                step: l.step_shares.max(1e-6),
            });
        }
    }

    let total_ending: f64 = rows.iter().map(|r| r.ending).sum();
    let total_locked: f64 = rows.iter().map(|r| r.locked).sum();
    let total_unlocked: f64 = rows.iter().map(|r| r.unlocked).sum();
    let mut facts = Vec::new();
    let mut md = String::new();

    if rows.is_empty() {
        md.push_str(if lang == "ja" {
            "このケースには口座別の実株数明細が紐づいていません（ウェイトのみの仮説構成です・新規実行なし・$0）。"
        } else {
            "No per-account share inventory is attached to this run (weight-only hypothetical book; 0 new runs, $0)."
        });
        return (md, facts);
    }

    let fmt_sh = |v: f64| {
        if (v - v.round()).abs() < 1e-6 {
            format!("{v:.0}")
        } else {
            format!("{v:.2}")
        }
    };

    if lang == "ja" {
        md.push_str(&format!(
            "**`{target_ticker}` 口座別残高（読取専用・新規実行なし・$0）:** 合計 **{}株**（ロック {}株・売却可能 **{}株**）。\n\n",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ));
        md.push_str("| 口座 | 変更前 | 変更 | 変更後 | ロック | 売却可能 |\n|---|---:|---:|---:|---:|---:|\n");
    } else {
        md.push_str(&format!(
            "**`{target_ticker}` Account Inventory (read-only · 0 new runs · $0):** Total **{} shares** ({} locked, **{} unlocked**).\n\n",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ));
        md.push_str("| Account | Before | Change | After | Locked | Unlocked |\n|---|---:|---:|---:|---:|---:|\n");
    }

    for r in &rows {
        let bef_s = r.before.map(fmt_sh).unwrap_or_else(|| "—".to_string());
        let del_s = r
            .delta
            .map(|d| {
                if (d - d.round()).abs() < 1e-6 {
                    format!("{d:+.0}")
                } else {
                    format!("{d:+.2}")
                }
            })
            .unwrap_or_else(|| "—".to_string());
        md.push_str(&format!(
            "| {} | {} | {} | **{}** | {} | **{}** |\n",
            r.label,
            bef_s,
            del_s,
            fmt_sh(r.ending),
            fmt_sh(r.locked),
            fmt_sh(r.unlocked)
        ));
        facts.push(TraceableFact {
            label: format!("{} ({target_ticker})", r.label),
            value_display: format!(
                "{} shares ({} locked, {} unlocked)",
                fmt_sh(r.ending),
                fmt_sh(r.locked),
                fmt_sh(r.unlocked)
            ),
            run_id: run.run_id.clone(),
            metric: "account_share_inventory".to_string(),
            formula: format!(
                "ending={} - locked={} = {} unlocked (step {})",
                fmt_sh(r.ending),
                fmt_sh(r.locked),
                fmt_sh(r.unlocked),
                fmt_sh(r.step)
            ),
            denominator: None,
            sign_convention: "positive = remaining share count".to_string(),
            currency: disp_ccy.to_string(),
            horizon: run.horizon_label.clone(),
            exclusions: Vec::new(),
            rows: Vec::new(),
        });
    }
    facts.push(TraceableFact {
        label: format!("Total {target_ticker} remaining"),
        value_display: format!(
            "{} shares ({} unlocked)",
            fmt_sh(total_ending),
            fmt_sh(total_unlocked)
        ),
        run_id: run.run_id.clone(),
        metric: "total_share_inventory".to_string(),
        formula: format!(
            "sum(ending)={} - sum(locked)={} = {} unlocked",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ),
        denominator: None,
        sign_convention: "positive = remaining share count".to_string(),
        currency: disp_ccy.to_string(),
        horizon: run.horizon_label.clone(),
        exclusions: Vec::new(),
        rows: Vec::new(),
    });

    if let Some(ref pr) = prov {
        if let Some(ref fs) = pr.fee_summary {
            let gross_d =
                convert_amount_via_run_fx(run, fs.gross_transfer_reporting, &fs.currency, disp_ccy)
                    .unwrap_or(fs.gross_transfer_reporting);
            let fee_d =
                convert_amount_via_run_fx(run, fs.total_fee_reporting, &fs.currency, disp_ccy)
                    .unwrap_or(fs.total_fee_reporting);
            let net_cash_d =
                convert_amount_via_run_fx(run, fs.net_cash_delta_reporting, &fs.currency, disp_ccy)
                    .unwrap_or(fs.net_cash_delta_reporting);
            let post_nav_d =
                convert_amount_via_run_fx(run, fs.post_fee_nav_reporting, &fs.currency, disp_ccy)
                    .unwrap_or(fs.post_fee_nav_reporting);
            let (_, net_pnl_d) = run_net_pnl_pct_and_rep(run, disp_ccy);
            let pnl_note = net_pnl_d
                .map(|v| format!(" · net scenario P&L {}", format_signed_money(v, disp_ccy)))
                .unwrap_or_default();
            if lang == "ja" {
                md.push_str(&format!(
                    "\n- **キャッシュ・資産残高:** グロス {} · 手数料 {} · 純キャッシュ変動 {} · 手数料控除後NAV {}{pnl_note}\n",
                    format_money(gross_d, disp_ccy),
                    format_money(fee_d, disp_ccy),
                    format_signed_money(net_cash_d, disp_ccy),
                    format_money(post_nav_d, disp_ccy)
                ));
            } else {
                md.push_str(&format!(
                    "\n- **Cash & post-fee balance sheet:** gross {} · explicit fees {} · net cash {} · post-fee NAV {}{pnl_note}\n",
                    format_money(gross_d, disp_ccy),
                    format_money(fee_d, disp_ccy),
                    format_signed_money(net_cash_d, disp_ccy),
                    format_money(post_nav_d, disp_ccy)
                ));
            }
        }
    }

    if let Some(extra) = extra_trim_shares.filter(|v| v.is_finite() && *v > 0.0) {
        let max_step_supply: f64 = rows
            .iter()
            .map(|r| ((r.unlocked / r.step) + 1e-9).floor().max(0.0) * r.step)
            .sum();
        let feasible = extra <= total_unlocked + 1e-9 && extra <= max_step_supply + 1e-9;
        if lang == "ja" {
            if feasible {
                md.push_str(&format!(
                    "\n- **追加 {}株削減の可否:** 可能（売却可能残高 {}株 >= {}株）。実行していません。\n",
                    fmt_sh(extra),
                    fmt_sh(total_unlocked),
                    fmt_sh(extra)
                ));
            } else {
                md.push_str(&format!(
                    "\n- **追加 {}株削減の可否:** **いいえ（不可）** — 売却可能なアンロック株は残り **{}株** のみ（{}株に不足）のため、追加 {}株の削減は口座ロック制約に違反します。\n",
                    fmt_sh(extra),
                    fmt_sh(total_unlocked),
                    fmt_sh(extra),
                    fmt_sh(extra)
                ));
            }
        } else if feasible {
            md.push_str(&format!(
                "\n- **Can you trim another {} shares?** **Yes** — {} unlocked share(s) remain across eligible accounts (read-only check; 0 new runs).\n",
                fmt_sh(extra),
                fmt_sh(total_unlocked)
            ));
        } else {
            md.push_str(&format!(
                "\n- **Can you trim another {} shares?** **No** — only **{} unlocked share(s)** remain (cannot supply {} shares under current account locks and step constraints; 0 new runs).\n",
                fmt_sh(extra),
                fmt_sh(total_unlocked),
                fmt_sh(extra)
            ));
        }
        facts.push(TraceableFact {
            label: format!("Additional {} share trim feasible", fmt_sh(extra)),
            value_display: if feasible {
                "Yes".to_string()
            } else {
                "No".to_string()
            },
            run_id: run.run_id.clone(),
            metric: "additional_trim_feasibility".to_string(),
            formula: format!(
                "requested={} <= unlocked={} and step_supply={}",
                fmt_sh(extra),
                fmt_sh(total_unlocked),
                fmt_sh(max_step_supply)
            ),
            denominator: None,
            sign_convention: "boolean feasibility under account locks & step rules".to_string(),
            currency: disp_ccy.to_string(),
            horizon: run.horizon_label.clone(),
            exclusions: Vec::new(),
            rows: Vec::new(),
        });
    }

    (md, facts)
}
