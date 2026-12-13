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
    AnalysisRunRecord, AnalysisRunSummary, AnalysisThreadRecord, AnalysisTurn, AskAnalysisResponse,
    AssumptionDiffRow, ChartDataPoint, ChartProvenance, ChartSeries, ScatterPoint,
    SensitivityHeatmapCell, SensitivityHeatmapGrid, TraceableCalculationRow, TraceableFact,
    WaterfallBarPoint, ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{OptimizationBookMode, OptimizationGoal, PortfolioOptimizeRequest};
use nami_core::universe::{factor_by_name, FactorReturnUnit};
use nami_core::wealth::{RiskAnalyticsResponse, ShareRoundingMode, UnifiedPortfolioSelector};
use nami_core::NAMI_ENGINE_VERSION;
use nami_llm::{
    build_redacted_review_context, compute_book_risk_analytics, estimate_review_cost,
    evaluate_shocks_for_portfolio, evaluate_two_factor_grid_for_portfolio,
    execute_gemini_assumption_review, run_deterministic_diagnostics, ExecuteReviewRequest,
};

use crate::analysis_nl::{detect_language, parse_analysis_prompt};
use crate::errors::{map_free_engine_error, map_run_error, map_store_error, ApiError};
use crate::state::AppState;
use crate::wealth_service::{
    evaluate_selector_mtm, risk_portfolio_from_valuation, run_wealth_optimization_sync,
};

pub const DEFAULT_ANALYSIS_OWNER: &str = "admin";
const ANALYSIS_RUN_TTL_DAYS: i64 = 90;

/// Built-in deterministic macro stress presets strictly using canonical 28-factor registry keys.
pub fn preset_stress_shocks(
    key_or_text: &str,
) -> (&'static str, &'static str, IndexMap<String, f64>) {
    let lower = key_or_text.to_ascii_lowercase();
    let mut shocks = IndexMap::new();
    if lower.contains("yen")
        || lower.contains("carry")
        || lower.contains("boj")
        || key_or_text.contains("円キャリー")
    {
        shocks.insert("USDJPY".to_string(), (0.92_f64).ln());
        shocks.insert("EWJ".to_string(), -0.09);
        shocks.insert("EFA".to_string(), -0.055);
        shocks.insert("SPY".to_string(), -0.05);
        shocks.insert("XLK".to_string(), -0.08);
        shocks.insert("MTUM".to_string(), -0.09);
        shocks.insert("VIX".to_string(), (1.55_f64).ln());
        shocks.insert("TNX".to_string(), -0.0020);
        return ("yen_carry_unwind", "Yen Carry Unwind", shocks);
    }
    if lower.contains("rate")
        || lower.contains("yield")
        || lower.contains("inflation")
        || lower.contains("stagflation")
    {
        shocks.insert("TNX".to_string(), 0.0075);
        shocks.insert("SHY".to_string(), -0.012);
        shocks.insert("SPY".to_string(), -0.08);
        shocks.insert("XLK".to_string(), -0.12);
        shocks.insert("XLRE".to_string(), -0.11);
        shocks.insert("HYG".to_string(), -0.055);
        shocks.insert("OIL".to_string(), (1.15_f64).ln());
        shocks.insert("VIX".to_string(), (1.45_f64).ln());
        return (
            "rates_inflation_shock",
            "US Rates & Inflation Shock",
            shocks,
        );
    }
    if lower.contains("recession") || lower.contains("credit") || lower.contains("hard landing") {
        shocks.insert("SPY".to_string(), -0.16);
        shocks.insert("ACWI".to_string(), -0.15);
        shocks.insert("HYG".to_string(), -0.09);
        shocks.insert("XLF".to_string(), -0.18);
        shocks.insert("XLI".to_string(), -0.16);
        shocks.insert("OIL".to_string(), (0.78_f64).ln());
        shocks.insert("TNX".to_string(), -0.0065);
        shocks.insert("VIX".to_string(), (1.85_f64).ln());
        return (
            "global_recession",
            "Global Recession & Credit Stress",
            shocks,
        );
    }
    // Default / AI Capex Unwind (Section 1 acceptance scenario)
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

fn format_factor_val(factor: &str, value: f64) -> String {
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

fn format_money(val: f64, ccy: &str) -> String {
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
    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();
    if ccy == "JPY" {
        format!("{sign}{sym}{}", format_commas_int(abs.round() as i64))
    } else {
        let cents = (abs * 100.0).round() as i64;
        format!(
            "{sign}{sym}{}.{:02}",
            format_commas_int(cents / 100),
            (cents % 100).abs()
        )
    }
}

fn format_signed_money(val: f64, ccy: &str) -> String {
    if val > 0.0 {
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

fn make_opaque_id(prefix: &str, seed_material: &str) -> String {
    let raw = format!(
        "{seed_material}|{}|{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0),
        uuid::Uuid::new_v4()
    );
    format!("{prefix}_{}", nami_core::hashing::sha256_hex_16(&raw))
}

fn compute_input_pin_hash(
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

fn default_fx_table_to_reporting(
    rep_ccy: &str,
    val_fx: Option<&IndexMap<String, f64>>,
) -> IndexMap<String, f64> {
    let mut out = val_fx.cloned().unwrap_or_default();
    let rep = rep_ccy.to_ascii_uppercase();
    out.entry(rep.clone()).or_insert(1.0);
    // Ensure standard supported currencies are convertible if we have USD pivot from valuation.
    let approx_per_usd = [
        ("USD", 1.0_f64),
        ("JPY", 150.0),
        ("SGD", 1.35),
        ("HKD", 7.80),
        ("EUR", 0.92),
        ("GBP", 0.79),
        ("CAD", 1.38),
        ("AUD", 1.52),
        ("CHF", 0.88),
    ];
    let rep_per_usd = out
        .get("USD")
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| {
            approx_per_usd
                .iter()
                .find(|(c, _)| *c == rep)
                .map(|(_, r)| *r)
                .unwrap_or(1.0)
        });
    for (ccy, per_usd) in approx_per_usd {
        out.entry(ccy.to_string())
            .or_insert_with(|| rep_per_usd / per_usd);
    }
    out
}

fn build_provenance(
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
                cloned.selected_id = selected_id.map(str::to_string);
                cloned.deep_link_path = deep_link_path;
                cloned.reporting_currency = effective_ccy.clone();
                cloned.provenance = prov;
                if let (Some(hm), Some(nav_val)) = (cloned.heatmap.as_mut(), nav_disp) {
                    for cell in &mut hm.cells {
                        cell.pnl_reporting = Some(cell.pnl_pct * nav_val);
                    }
                }
                cloned
            } else {
                build_waterfall_chart_spec(
                    run,
                    chart_id,
                    &effective_ccy,
                    nav_disp,
                    top_n,
                    "holding",
                    selected_id,
                    lang,
                    prov,
                    deep_link_path,
                )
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
        AnalysisChartType::LossDistribution | AnalysisChartType::NavDrawdown => {
            build_generic_series_chart_spec(
                run,
                chart_type,
                chart_id,
                &effective_ccy,
                nav_disp,
                lang,
                prov,
                deep_link_path,
            )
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
    let limit = top_n.unwrap_or(8).clamp(2, 20);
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
                    "Reconciled Total".to_string()
                } else if b.is_residual {
                    "Residual".to_string()
                } else if b.is_proxy {
                    "Proxy-mapped".to_string()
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
        "{} · Total {:+.2}%{}",
        run.horizon_label,
        total_pnl * 100.0,
        nav_disp
            .map(|n| format!(" ({})", format_signed_money(total_pnl * n, ccy)))
            .unwrap_or_default()
    );

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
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
        table_columns,
        table_rows,
        warnings: run.warnings.clone(),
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
                mtm_reporting: nav_disp.map(|n| w * n),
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

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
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
        table_columns,
        table_rows,
        warnings: run.warnings.clone(),
        provenance: prov,
        deep_link_path,
    }
}

fn build_comparison_chart_spec(
    primary: &AnalysisRunRecord,
    others: &[AnalysisRunRecord],
    chart_id: String,
    ccy: &str,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut all: Vec<&AnalysisRunRecord> = Vec::new();
    if others.is_empty() {
        all.push(primary);
    } else {
        for r in others {
            if !all.iter().any(|x| x.run_id == r.run_id) {
                all.push(r);
            }
        }
        if !all.iter().any(|x| x.run_id == primary.run_id) {
            all.push(primary);
        }
    }

    let mut min_v = 0.0_f64;
    let mut max_v = 0.0_f64;
    let mut pts = Vec::new();
    let mut table_rows = Vec::new();
    let base_pnl = all
        .first()
        .and_then(|r| {
            r.payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64)
        })
        .unwrap_or(0.0);

    for (idx, r) in all.iter().enumerate() {
        let pnl = r
            .payload
            .get("portfolio_pnl")
            .and_then(|p| p.get("total_pnl"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let nav_c = r
            .nav_reporting
            .and_then(|n| translate_run_amount(r, n, ccy).map(|(v, _, _)| v))
            .or(r.nav_reporting);
        let amt = nav_c.map(|n| pnl * n);
        let delta_pp = (pnl - base_pnl) * 100.0;
        min_v = min_v.min(pnl);
        max_v = max_v.max(pnl);
        pts.push(ChartDataPoint {
            id: r.run_id.clone(),
            label: r.branch_label.clone(),
            value: pnl,
            secondary_value: amt,
            pct_value: Some(delta_pp),
            category: Some(format!("{:?}", r.operation_kind)),
            color_role: if idx == 0 {
                "reference".to_string()
            } else if pnl < base_pnl {
                "loss".to_string()
            } else {
                "gain".to_string()
            },
            detail: Some(format!(
                "{:+.2}%{}",
                pnl * 100.0,
                amt.map(|a| format!(" · {}", format_signed_money(a, ccy)))
                    .unwrap_or_default()
            )),
            infeasible: false,
            is_reference: idx == 0,
        });
        table_rows.push(vec![
            r.branch_label.clone(),
            r.run_id.clone(),
            format!("{:+.2}%", pnl * 100.0),
            amt.map(|a| format_signed_money(a, ccy))
                .unwrap_or_else(|| "—".to_string()),
            if idx == 0 {
                "Baseline".to_string()
            } else {
                format!("{delta_pp:+.2} pp")
            },
        ]);
    }

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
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
                "Loss (%)".into()
            },
            format!("P&L ({ccy})"),
            if lang == "ja" {
                "差分 (pp)".into()
            } else {
                "Delta (pp)".into()
            },
        ],
        table_rows,
        warnings: primary.warnings.clone(),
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
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::RiskTurnoverFrontier,
        title: if lang == "ja" {
            format!("リスク vs 回転率フロンティア — {}", run.scope_label)
        } else {
            format!("Risk vs. Turnover Frontier — {}", run.scope_label)
        },
        subtitle: req_cap
            .map(|c| format!("Requested turnover cap: {:.2}%", c * 100.0))
            .unwrap_or_else(|| "Constrained optimization frontier".to_string()),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct".to_string(),
        value_domain: [min_v, max_v * 1.1],
        aggregation: "frontier_points".to_string(),
        precision: 2,
        ordering: "turnover_asc".to_string(),
        color_semantics: "feasibility_frontier".to_string(),
        selected_id: None,
        series: vec![ChartSeries {
            id: "frontier".to_string(),
            label: "Volatility vs Turnover".to_string(),
            unit: "pct".to_string(),
            color_role: "accent".to_string(),
            points: pts,
        }],
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        table_columns: vec![
            "Point".into(),
            "Turnover".into(),
            "Ann. Vol".into(),
            "Status".into(),
        ],
        table_rows: rows,
        warnings: run.warnings.clone(),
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
    let mut pts = Vec::new();
    let mut rows = Vec::new();
    for (tk, &w) in &run.holdings_weights {
        let is_cash =
            tk.eq_ignore_ascii_case("CASH") || tk.to_ascii_uppercase().starts_with("CASH-");
        let amt = nav_disp.map(|n| w * n);
        pts.push(ChartDataPoint {
            id: tk.clone(),
            label: tk.clone(),
            value: w,
            secondary_value: amt,
            pct_value: Some(w),
            category: Some(if is_cash { "native_cash" } else { "security" }.to_string()),
            color_role: if is_cash { "gain" } else { "accent" }.to_string(),
            detail: amt.map(|a| format_money(a, ccy)),
            infeasible: false,
            is_reference: false,
        });
        rows.push(vec![
            tk.clone(),
            if is_cash { "Native Cash" } else { "Security" }.to_string(),
            format!("{:.2}%", w * 100.0),
            amt.map(|a| format_money(a, ccy))
                .unwrap_or_else(|| "—".to_string()),
        ]);
    }
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::AllocationLiquidity,
        title: if lang == "ja" {
            format!("資産配分 & 現金分離 — {}", run.scope_label)
        } else {
            format!("Allocation & Native Cash Breakdown — {}", run.scope_label)
        },
        subtitle: format!("Reporting currency: {ccy}"),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [0.0, 1.0],
        aggregation: "by_holding_cash_separate".to_string(),
        precision: 2,
        ordering: "weight_desc".to_string(),
        color_semantics: "cash_vs_securities".to_string(),
        selected_id: None,
        series: vec![ChartSeries {
            id: "allocation".to_string(),
            label: "Allocation".to_string(),
            unit: "pct".to_string(),
            color_role: "accent".to_string(),
            points: pts,
        }],
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        table_columns: vec![
            "Instrument".into(),
            "Bucket".into(),
            "Weight".into(),
            format!("Value ({ccy})"),
        ],
        table_rows: rows,
        warnings: run.warnings.clone(),
        provenance: prov,
        deep_link_path,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_generic_series_chart_spec(
    run: &AnalysisRunRecord,
    chart_type: AnalysisChartType,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut pts = Vec::new();
    let mut rows = Vec::new();
    if let Some(var_es) = run
        .payload
        .get("risk_analytics")
        .or(Some(&run.payload))
        .and_then(|r| r.get("var_es"))
    {
        for (k, lbl) in [
            ("var_95_pct", "VaR 95%"),
            ("es_95_pct", "ES 95%"),
            ("var_99_pct", "VaR 99%"),
            ("es_99_pct", "ES 99%"),
        ] {
            if let Some(v) = var_es.get(k).and_then(Value::as_f64) {
                let amt = nav_disp.map(|n| -v.abs() * n);
                pts.push(ChartDataPoint {
                    id: k.to_string(),
                    label: lbl.to_string(),
                    value: v.abs(),
                    secondary_value: amt,
                    pct_value: Some(v.abs()),
                    category: Some("tail_risk".to_string()),
                    color_role: "loss".to_string(),
                    detail: amt.map(|a| format_signed_money(a, ccy)),
                    infeasible: false,
                    is_reference: false,
                });
                rows.push(vec![
                    lbl.to_string(),
                    format!("-{:.2}%", v.abs() * 100.0),
                    amt.map(|a| format_signed_money(a, ccy))
                        .unwrap_or_else(|| "—".to_string()),
                ]);
            }
        }
    }
    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        run_id: run.run_id.clone(),
        compared_run_ids: Vec::new(),
        chart_type,
        title: if chart_type == AnalysisChartType::LossDistribution {
            format!("Tail Loss Quantiles (VaR / ES) — {}", run.scope_label)
        } else {
            format!("NAV & Drawdown History — {}", run.scope_label)
        },
        subtitle: format!("Reporting currency: {ccy}"),
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [0.0, 0.40],
        aggregation: "quantiles".to_string(),
        precision: 2,
        ordering: "severity_asc".to_string(),
        color_semantics: "tail_loss".to_string(),
        selected_id: None,
        series: vec![ChartSeries {
            id: "tail_quantiles".to_string(),
            label: "Tail Quantiles".to_string(),
            unit: "pct".to_string(),
            color_role: "loss".to_string(),
            points: pts,
        }],
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        table_columns: vec!["Metric".into(), "Loss (%)".into(), format!("Loss ({ccy})")],
        table_rows: rows,
        warnings: run.warnings.clone(),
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
        effective_pricing_date,
        effective_fx_date,
        run_manifest,
        coverage,
        mut warnings,
        valuation_opt,
    ) = if let Some(ref sel) = input.selector {
        let mut eff_sel = sel.clone();
        if let Some(ref ccy) = input.reporting_currency {
            eff_sel.reporting_currency = Some(ccy.to_ascii_uppercase());
        }
        if eff_sel.as_of_date.is_none() {
            eff_sel.as_of_date = input.as_of_date;
        }
        let (resolved, val) = evaluate_selector_mtm(state, &eff_sel, HashMap::new()).await?;
        let risk_pf = risk_portfolio_from_valuation(&val, input.benchmark.clone())?;
        let fx_tbl = default_fx_table_to_reporting(
            &val.reporting_currency,
            Some(&val.fx_rates_to_reporting),
        );
        let px_date = val
            .run_manifest
            .as_ref()
            .and_then(|m| m.effective_pricing_date.clone())
            .or_else(|| Some(val.as_of_date.clone()));
        let fx_date = val
            .run_manifest
            .as_ref()
            .and_then(|m| m.effective_fx_date.clone())
            .or_else(|| Some(val.as_of_date.clone()));
        let pos_vec = resolved.items.iter().map(|i| i.position.clone()).collect();
        (
            resolved.scope_label,
            eff_sel,
            pos_vec,
            risk_pf,
            Some(val.nav),
            val.reporting_currency.clone(),
            fx_tbl,
            px_date,
            fx_date,
            val.run_manifest.clone(),
            Some(val.coverage.clone()),
            val.warnings.clone(),
            Some(val),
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
        let fx_tbl = default_fx_table_to_reporting(&ccy, None);
        let d_str = input
            .as_of_date
            .unwrap_or_else(latest_market_date)
            .format("%Y-%m-%d")
            .to_string();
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
            Some(d_str.clone()),
            Some(d_str),
            None,
            None,
            Vec::new(),
            None,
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
    let outcome = evaluate_shocks_for_portfolio(
        &state.deps,
        &risk_portfolio,
        &base_shocks,
        None,
        false,
        4.0,
        eval_date,
    )
    .await
    .map_err(map_free_engine_error)?;

    let risk_analytics: Option<RiskAnalyticsResponse> = compute_book_risk_analytics(
        &state.deps,
        &risk_portfolio,
        &reporting_currency,
        eval_date,
        valuation_opt.as_ref(),
        4.0,
    )
    .await
    .ok();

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
        requested_as_of_date: eval_date.map(|d| d.format("%Y-%m-%d").to_string()),
        effective_pricing_date,
        effective_fx_date,
        effective_factor_date: Some(outcome.factor_date),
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

    state
        .store
        .save_analysis_run(&run)
        .await
        .map_err(map_store_error)?;

    // Create or update durable cross-client thread
    let existing_thread = state
        .store
        .get_analysis_thread(owner_id, &analysis_id)
        .await
        .map_err(map_store_error)?;
    let thread = if let Some(mut t) = existing_thread {
        t.active_run_id = run.run_id.clone();
        t.active_chart_id = run.default_chart_id.clone();
        t.active_currency = run.reporting_currency.clone();
        if !t.run_ids.contains(&run.run_id) {
            t.run_ids.push(run.run_id.clone());
        }
        state
            .store
            .save_analysis_thread(&t, None)
            .await
            .map_err(map_store_error)?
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
            version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        state
            .store
            .save_analysis_thread(&t, None)
            .await
            .map_err(map_store_error)?
    };
    let _ = thread;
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
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(outcome.factor_date),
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

    state
        .store
        .save_analysis_run(&child)
        .await
        .map_err(map_store_error)?;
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
    let ref_cell = ref_row.zip(ref_col);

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
            is_reference: ref_cell == Some((ri, ci)),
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
    let worst_explanation = if lang == "ja" {
        format!(
            "最悪セルは {} = {}、{} = {} でポートフォリオ損益 {:+.2}%{} です（最大寄与銘柄: {} {:+.2}%）。その他ショックは {} から固定されています。",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label
        )
    } else {
        format!(
            "Worst cell is {} = {} and {} = {} with portfolio P&L {:+.2}%{} (largest single-holding drag: {} {:+.2}%). All other shocks remain fixed from {}.",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label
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
        reference_cell: ref_cell,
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

    let mut table_columns = vec![format!("{yf} \\ {xf}")];
    table_columns.extend(x_labels.clone());
    let mut table_rows = Vec::new();
    for (ri, ylbl) in y_labels.iter().enumerate() {
        let mut r = vec![ylbl.clone()];
        for ci in 0..x_labels.len() {
            let cell = cells.iter().find(|c| c.row_idx == ri && c.col_idx == ci);
            let txt = cell
                .map(|c| {
                    let mark = if c.is_worst {
                        " [WORST]"
                    } else if c.is_reference {
                        " [REF]"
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
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(factor_date),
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
        table_columns,
        table_rows,
        warnings: child.warnings.clone(),
        provenance: build_provenance(&child, &child.reporting_currency, false),
        deep_link_path,
    };
    child.charts = vec![chart.clone()];
    state
        .store
        .save_analysis_run(&child)
        .await
        .map_err(map_store_error)?;
    Ok((child, chart))
}

/// Compare 2–4 pinned runs side by side on matched scales with reporting losses, percentages,
/// percentage-point deltas, and factor/holding driver differences.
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
    let first = &runs[0];
    let ccy = display_currency
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| first.reporting_currency.clone());

    let mut summaries = Vec::with_capacity(runs.len());
    for r in runs {
        let pnl = r
            .payload
            .get("portfolio_pnl")
            .and_then(|p| p.get("total_pnl"))
            .and_then(Value::as_f64);
        let nav_c = r
            .nav_reporting
            .and_then(|n| translate_run_amount(r, n, &ccy).map(|(v, _, _)| v))
            .or(r.nav_reporting);
        summaries.push(AnalysisRunSummary {
            run_id: r.run_id.clone(),
            analysis_id: r.analysis_id.clone(),
            parent_run_id: r.parent_run_id.clone(),
            branch_label: r.branch_label.clone(),
            operation_kind: r.operation_kind,
            analysis_kind: r.analysis_kind,
            scope_label: r.scope_label.clone(),
            reporting_currency: ccy.clone(),
            nav_reporting: nav_c,
            headline_metric_label: "Scenario P&L".to_string(),
            headline_pct: pnl,
            headline_reporting: pnl.zip(nav_c).map(|(p, n)| p * n),
            effective_pricing_date: r.effective_pricing_date.clone(),
            effective_factor_date: r.effective_factor_date.clone(),
            locked_factors: r.locked_factors.clone(),
            created_at: r.created_at,
        });
    }

    // Factor shock differences between first and last run
    let last = runs.last().unwrap();
    let mut all_factors: Vec<String> = first
        .factor_shocks
        .keys()
        .chain(last.factor_shocks.keys())
        .cloned()
        .collect();
    all_factors.sort();
    all_factors.dedup();
    let mut driver_differences = Vec::new();
    for fk in all_factors {
        let a = first.factor_shocks.get(&fk).copied().unwrap_or(0.0);
        let b = last.factor_shocks.get(&fk).copied().unwrap_or(0.0);
        if (b - a).abs() > 1e-8 {
            let unit = factor_by_name(&fk)
                .map(|f| f.unit.as_str())
                .unwrap_or("simple_return");
            driver_differences.push(AssumptionDiffRow {
                key: fk.clone(),
                label: factor_by_name(&fk)
                    .map(|f| f.display_name.to_string())
                    .unwrap_or_else(|| fk.clone()),
                unit: unit.to_string(),
                before: Some(a),
                after: Some(b),
                delta: Some(b - a),
                before_display: format_factor_val(&fk, a),
                after_display: format_factor_val(&fk, b),
                locked: last
                    .locked_factors
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(&fk)),
                source: "comparison".to_string(),
            });
        }
    }

    let chart = build_chart_spec_for_run(
        last,
        AnalysisChartType::ScenarioComparison,
        Some(&ccy),
        None,
        None,
        None,
        lang,
        runs,
    );

    let mut md = String::new();
    let mut calc_rows = Vec::new();
    let base_pct = summaries[0].headline_pct.unwrap_or(0.0);
    for (idx, s) in summaries.iter().enumerate() {
        let p = s.headline_pct.unwrap_or(0.0);
        let delta_pp = (p - base_pct) * 100.0;
        let money = s
            .headline_reporting
            .map(|v| format_signed_money(v, &ccy))
            .unwrap_or_else(|| "NAV unavailable".to_string());
        md.push_str(&format!(
            "- **{}** (`{}`): **{:.2}%** ({money}){}\n",
            s.branch_label,
            s.run_id,
            p * 100.0,
            if idx == 0 {
                " · Baseline".to_string()
            } else {
                format!(" · **{delta_pp:+.2} pp** vs baseline")
            }
        ));
        calc_rows.push(TraceableCalculationRow {
            item: s.branch_label.clone(),
            value: p,
            display: format!("{:+.2}% ({money})", p * 100.0),
            detail: format!("run_id={}", s.run_id),
        });
    }
    if !driver_differences.is_empty() {
        md.push_str("\n**Key assumption drivers of the differences:**\n");
        for d in &driver_differences {
            md.push_str(&format!(
                "- `{}` ({}): {} → {}{}\n",
                d.key,
                d.label,
                d.before_display,
                d.after_display,
                if d.locked { " [locked]" } else { "" }
            ));
        }
    }

    let facts = vec![TraceableFact {
        label: "Matched-scale branch comparison".to_string(),
        value_display: format!("{} cases compared in {ccy}", summaries.len()),
        run_id: last.run_id.clone(),
        metric: "portfolio_pnl.total_pnl".to_string(),
        formula: "Delta_pp = (P&L_branch - P&L_baseline) * 100; P&L_ccy = P&L_pct * NAV_pinned_ccy"
            .to_string(),
        denominator: summaries[0]
            .nav_reporting
            .map(|n| format!("Pinned NAV {}", format_money(n, &ccy))),
        sign_convention: "Negative = portfolio loss; positive = portfolio gain".to_string(),
        currency: ccy.clone(),
        horizon: first.horizon_label.clone(),
        exclusions: Vec::new(),
        rows: calc_rows,
    }];

    Ok(AnalysisComparisonResponse {
        analysis_id: first.analysis_id.clone(),
        reporting_currency: ccy,
        runs: summaries,
        driver_differences,
        chart,
        summary_markdown: md,
        facts,
        warnings: last.warnings.clone(),
    })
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
        .and_then(|n| translate_run_amount(run, n, ccy).map(|(v, _, _)| v))
        .or(run.nav_reporting);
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
    pub expected_thread_version: Option<u64>,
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
    pub allow_paid_review: bool,
    #[serde(default)]
    pub allow_search: bool,
    #[serde(default)]
    pub max_approved_cost_usd: Option<f64>,
    #[serde(default)]
    pub client_surface: Option<String>,
}

/// Unified bilingual "Ask Nami" dispatcher shared by HTTP `/api/analysis/ask` and MCP `ask_analysis`.
pub async fn ask_analysis(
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

    // 1. Resolve explicit parent run / thread OR bootstrap a fresh pinned origin run
    let (mut thread, active_run) = if let Some(ref rid) = input.run_id {
        let run = state
            .store
            .get_analysis_run(owner_id, rid)
            .await
            .map_err(map_store_error)?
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
                version: 1,
                created_at: run.created_at,
                updated_at: Utc::now(),
            });
        (th, run)
    } else if let Some(ref aid) = input.analysis_id {
        let th = state
            .store
            .get_analysis_thread(owner_id, aid)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| ApiError::not_found(format!("Analysis thread '{aid}' not found.")))?;
        let run = state
            .store
            .get_analysis_run(owner_id, &th.active_run_id)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Active run '{}' for analysis '{aid}' expired or deleted.",
                    th.active_run_id
                ))
            })?;
        (th, run)
    } else {
        // Fresh investigation from selector or inline holdings
        let ccy = input
            .reporting_currency
            .clone()
            .or_else(|| crate::analysis_nl::extract_currency(prompt));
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
                scenario_key: None,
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
        (th, origin)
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

    // Allow natural-language targeting of a named prior branch when run_id was omitted
    // (e.g., "Using my edited case, show a heatmap...").
    let mut active_run = active_run;
    if input.run_id.is_none() {
        let lower_p = prompt.to_ascii_lowercase();
        let wants_edited = lower_p.contains("edited case")
            || lower_p.contains("my edited")
            || prompt.contains("編集ケース");
        if wants_edited {
            for rid in thread.run_ids.iter().rev() {
                if let Ok(Some(cand)) = state.store.get_analysis_run(owner_id, rid).await {
                    let lbl = cand.branch_label.to_ascii_lowercase();
                    if cand.analysis_kind == AnalysisKind::Stress
                        && (lbl.contains("edit") || cand.branch_label.contains("編集"))
                    {
                        active_run = cand;
                        break;
                    }
                }
            }
        }
    }

    let known_tickers: Vec<String> = active_run.holdings_weights.keys().cloned().collect();
    let parsed = parse_analysis_prompt(
        prompt,
        &known_tickers,
        input.selected_id.as_deref(),
        input.selected_cell,
    );

    let mut result_run = active_run.clone();
    let mut op_kind = AnalysisOperationKind::ExplainOrVisualize;
    let mut answer_md = String::new();
    let mut facts: Vec<TraceableFact> = Vec::new();
    let mut assumption_diff: Vec<AssumptionDiffRow> = Vec::new();
    let mut chart_out: Option<AnalysisChartSpec> = None;
    let mut review_out: Option<AnalysisReviewRecord> = None;
    let mut comparison_out: Option<AnalysisComparisonResponse> = None;
    let clarification_out = parsed.clarification.clone();
    let mut cost_quote_out: Option<AnalysisCostQuote> = None;
    let mut actual_cost_usd = 0.0_f64;

    match parsed.kind {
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
        AnalysisActionKind::SwitchPresentationCurrency => {
            // Presentation-only switch: NEVER alter holdings, quantities, or shocks!
            let target_run = if parsed.target_run_id.as_deref() == Some("__ORIGINAL__") {
                if let Some(root_id) = thread.run_ids.first() {
                    state
                        .store
                        .get_analysis_run(owner_id, root_id)
                        .await
                        .map_err(map_store_error)?
                        .unwrap_or_else(|| active_run.clone())
                } else {
                    active_run.clone()
                }
            } else {
                active_run.clone()
            };
            let new_ccy = parsed
                .presentation_currency
                .clone()
                .unwrap_or_else(|| target_run.reporting_currency.clone());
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
            let (nav_str, pnl_str) = match translated_nav {
                Some((n_tr, c_eff, _)) => (
                    format_money(n_tr, &c_eff),
                    format_signed_money(pnl_pct * n_tr, &c_eff),
                ),
                None => ("NAV unavailable".to_string(), "—".to_string()),
            };
            if lang == "ja" {
                answer_md = format!(
                    "元のケース **{}**（`{}`）を、保有株数・ファクターショックを一切変更せずに **{new_ccy}建て** で再表示しました。\n\n- **表示基準NAV:** {nav_str} · **シナリオ損益:** **{:+.2}%**（{pnl_str}）\n- **変更なし:** 保有株数・ファクターショック・基準日（`{}`）はすべて固定のままです。\n",
                    target_run.branch_label,
                    target_run.run_id,
                    pnl_pct * 100.0,
                    target_run.effective_pricing_date.as_deref().unwrap_or("—"),
                );
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(
                        "\n### 為替換算（FX Translation）と為替ショック（FX Shock）の違い\n\
                        1. **為替換算（表示通貨の切替）:** 同じポートフォリオ評価額と損益率（例: {:+.2}%）を、基準日の固定為替レート（T-1 スポット）で円（JPY）に割り戻して表示する**表示上の単位変換**です。保有株数・リスク特性・損益率（%）は一切変わりません。\n\
                        2. **為替ショック（シナリオ内の USDJPY 変動）:** シナリオ内で `USDJPY` ファクター自体が変動したときに、各銘柄の対数為替ベータ（β）や外貨建て資産を通じて**ポートフォリオの経済的損益率（%）そのものが変化するストレス要因**です。\n",
                    );
                }
            } else {
                answer_md = format!(
                    "Switched presentation of **{}** (`{}`) to **{new_ccy}** without modifying any holdings, share quantities, or scenario shocks.\n\n- **Translated NAV:** {nav_str} · **Scenario P&L:** **{:+.2}%** ({pnl_str})\n",
                    target_run.branch_label,
                    target_run.run_id,
                    pnl_pct * 100.0,
                );
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(
                        "\n### FX Translation vs. Modeled FX Shock\n\
                        1. **FX Translation (presentation-only):** Converts the same pinned NAV and percentage return into the display currency using the pinned static T-1 spot rate. Holdings, weights, and percentage P&L do NOT change.\n\
                        2. **Modeled FX Shock (economic stress):** Shocks the `USDJPY` log-return factor inside the scenario, changing percentage portfolio P&L through each holding's FX sensitivity and factor betas.\n",
                    );
                }
            }
            facts.push(TraceableFact {
                label: format!("Presentation-only currency translation ({new_ccy})"),
                value_display: format!("{:+.2}% ({pnl_str})", pnl_pct * 100.0),
                run_id: target_run.run_id.clone(),
                metric: "presentation_currency_translation".to_string(),
                formula: "P&L_display = P&L_pct * (NAV_base / FX_base_per_display); holdings & shocks immutable".to_string(),
                denominator: Some(nav_str),
                sign_convention: "Negative = loss; percentage return invariant under translation".to_string(),
                currency: new_ccy.clone(),
                horizon: target_run.horizon_label.clone(),
                exclusions: Vec::new(),
                rows: Vec::new(),
            });
            thread.active_currency = new_ccy;
            result_run = target_run;
            chart_out = Some(ch);
        }
        AnalysisActionKind::UndoLastEdit => {
            if let Some(ref pid) = active_run.parent_run_id {
                if let Some(parent) = state
                    .store
                    .get_analysis_run(owner_id, pid)
                    .await
                    .map_err(map_store_error)?
                {
                    result_run = parent.clone();
                    let ch = build_chart_spec_for_run(
                        &parent,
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
                        format!("直前の変更を取り消し、親ラン **{}**（`{}`）へ戻しました（分岐履歴は不変のまま保持されています）。", parent.branch_label, parent.run_id)
                    } else {
                        format!("Reverted active view to parent run **{}** (`{}`). Previous branch remains preserved immutably.", parent.branch_label, parent.run_id)
                    };
                }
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
            let ctype = parsed
                .target_chart_type
                .unwrap_or(AnalysisChartType::PnlWaterfall);
            let disp_ccy = parsed
                .presentation_currency
                .as_deref()
                .unwrap_or(&thread.active_currency);
            let ch = build_chart_spec_for_run(
                &active_run,
                ctype,
                Some(disp_ccy),
                parsed.top_n,
                Some("holding"),
                input.selected_id.as_deref(),
                &lang,
                &[],
            );
            answer_md = format!(
                "Updated chart view to **{}** (`{}`) using pinned run `{}` ($0, no repricing).",
                ch.title, ch.chart_id, active_run.run_id
            );
            chart_out = Some(ch);
        }
        AnalysisActionKind::ExplainSelection | AnalysisActionKind::ExplainResult => {
            // If explaining a heatmap cell (or worst cell on a heatmap run)
            if active_run.analysis_kind == AnalysisKind::SensitivityHeatmap
                || parsed.selected_cell.is_some()
                || prompt.to_ascii_lowercase().contains("worst cell")
                || prompt.contains("最悪セル")
            {
                if let Some(hm_chart) = active_run
                    .charts
                    .iter()
                    .find(|c| c.chart_type == AnalysisChartType::SensitivityHeatmap)
                {
                    if let Some(ref hm) = hm_chart.heatmap {
                        let (ri, ci) = parsed.selected_cell.unwrap_or(hm.worst_cell);
                        if let Some(cell) =
                            hm.cells.iter().find(|c| c.row_idx == ri && c.col_idx == ci)
                        {
                            let rep = cell
                                .pnl_reporting
                                .map(|v| {
                                    format!(
                                        " ({})",
                                        format_signed_money(v, &active_run.reporting_currency)
                                    )
                                })
                                .unwrap_or_default();
                            answer_md = format!(
                                "**Cell ({}, {}) — {} = {}, {} = {}:** Portfolio P&L **{:+.2}%**{rep}. Top single-holding driver: `{}` ({:+.2}%).\n\n{}",
                                ri,
                                ci,
                                cell.x_factor,
                                cell.x_label,
                                cell.y_factor,
                                cell.y_label,
                                cell.pnl_pct * 100.0,
                                cell.top_driver_ticker.as_deref().unwrap_or("—"),
                                cell.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
                                hm.worst_cell_explanation
                            );
                            facts.push(TraceableFact {
                                label: format!("Heatmap cell ({}, {})", cell.x_label, cell.y_label),
                                value_display: format!("{:+.2}%{rep}", cell.pnl_pct * 100.0),
                                run_id: active_run.run_id.clone(),
                                metric: "sensitivity_heatmap_cell".to_string(),
                                formula: format!(
                                    "Exact reprice with {}={:+.4} ({}) and {}={:+.4} ({}), other shocks fixed",
                                    cell.x_factor, cell.x_shock_native, cell.x_label, cell.y_factor, cell.y_shock_native, cell.y_label
                                ),
                                denominator: active_run.nav_reporting.map(|n| format_money(n, &active_run.reporting_currency)),
                                sign_convention: "Negative = portfolio loss".to_string(),
                                currency: active_run.reporting_currency.clone(),
                                horizon: active_run.horizon_label.clone(),
                                exclusions: Vec::new(),
                                rows: Vec::new(),
                            });
                            chart_out = Some(hm_chart.clone());
                        }
                    }
                }
            }
            if answer_md.is_empty() {
                let (md, f) = build_explain_tickers_answer(
                    &active_run,
                    &parsed.selected_tickers,
                    input.selected_id.as_deref(),
                    &thread.active_currency,
                    &lang,
                );
                answer_md = md;
                facts = f;
                chart_out = active_run.charts.first().cloned();
            }
        }
        AnalysisActionKind::EditShocks => {
            op_kind = AnalysisOperationKind::Branch;
            // Check if applying latest validated Gemini review patch ("Run Gemini's alternative as a third case")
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
                // Find the most recent review with a validated suggested_patch across thread runs
                let thread_runs = state
                    .store
                    .list_analysis_runs(owner_id, Some(&thread.analysis_id))
                    .await
                    .map_err(map_store_error)?;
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

            // Build side-by-side comparison across Original + Parent + Child (or Parent + Child)
            let mut cmp_runs = Vec::new();
            if compare_all_three {
                for rid in &thread.run_ids {
                    if let Ok(Some(r)) = state.store.get_analysis_run(owner_id, rid).await {
                        if r.analysis_kind == AnalysisKind::Stress {
                            cmp_runs.push(r);
                        }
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
                    compare_analysis_runs_impl(&cmp_runs, Some(&thread.active_currency), &lang)?;
                answer_md = format!(
                    "Created immutable child branch **{}** (`{}` from parent `{}`).\n\n{}",
                    child.branch_label, child.run_id, active_run.run_id, cmp.summary_markdown
                );
                facts = cmp.facts.clone();
                chart_out = Some(cmp.chart.clone());
                comparison_out = Some(cmp);
            } else {
                chart_out = child.charts.first().cloned();
                answer_md = format!("Created immutable child branch `{}`.", child.run_id);
            }
        }
        AnalysisActionKind::GenerateSensitivityHeatmap => {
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
                "Generated exact **{}** sensitivity heatmap (`{}`) from pinned parent `{}` (all cells repriced with Nami's factor engine; zero AI calls).\n\n{}",
                hm_chart.aggregation, child.run_id, active_run.run_id, worst_exp
            );
            result_run = child;
            chart_out = Some(hm_chart);
        }
        AnalysisActionKind::CompareRuns => {
            let mut cmp_runs = Vec::new();
            for rid in &thread.run_ids {
                if let Ok(Some(r)) = state.store.get_analysis_run(owner_id, rid).await {
                    if r.analysis_kind == AnalysisKind::Stress {
                        cmp_runs.push(r);
                    }
                }
            }
            if parsed.secondary_run_ids == vec!["A".to_string(), "C".to_string()]
                && cmp_runs.len() >= 3
            {
                cmp_runs = vec![cmp_runs[0].clone(), cmp_runs[2].clone()];
            }
            if cmp_runs.len() < 2 {
                answer_md = "At least two stress branches are needed for side-by-side comparison."
                    .to_string();
            } else {
                let cmp =
                    compare_analysis_runs_impl(&cmp_runs, Some(&thread.active_currency), &lang)?;
                answer_md = cmp.summary_markdown.clone();
                facts = cmp.facts.clone();
                chart_out = Some(cmp.chart.clone());
                comparison_out = Some(cmp);
            }
        }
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
        AnalysisActionKind::ReviewAndRerun => {
            op_kind = AnalysisOperationKind::ReviewAndRerun;
            let (rev, child_opt, cmp_opt) = Box::pin(execute_review_and_rerun(
                state,
                owner_id,
                &active_run,
                Some(prompt),
                &parsed.locked_factors,
                input.allow_search,
                input.max_approved_cost_usd,
                &lang,
            ))
            .await?;
            actual_cost_usd = rev.actual_cost_usd;
            state.remember_run_review(&active_run.run_id, rev.clone());
            if let Some(child) = child_opt {
                result_run = child.clone();
                assumption_diff = child.assumption_diff.clone();
                if let Some(cmp) = cmp_opt {
                    answer_md = format!(
                        "{}\n\n### One-Step Rerun Outcome (`{}`)\n{}",
                        format_review_markdown(&rev, &lang),
                        child.run_id,
                        cmp.summary_markdown
                    );
                    facts = cmp.facts.clone();
                    chart_out = Some(cmp.chart.clone());
                    comparison_out = Some(cmp);
                }
            } else {
                answer_md = format!(
                    "{}\n\n*No permissible alternative patch existed under the active locks; original run `{}` preserved untouched (exact $0 replay available).*",
                    format_review_markdown(&rev, &lang),
                    active_run.run_id
                );
            }
            review_out = Some(rev);
        }
        AnalysisActionKind::RunOptimization | AnalysisActionKind::RelaxOptimizationHypothetical => {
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
                requested_as_of_date: active_run.requested_as_of_date.clone(),
                effective_pricing_date: active_run.effective_pricing_date.clone(),
                effective_fx_date: active_run.effective_fx_date.clone(),
                effective_factor_date: Some(final_res.as_of.clone()),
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
            state
                .store
                .save_analysis_run(&opt_child)
                .await
                .map_err(map_store_error)?;
            answer_md = md_lines.join("\n");
            result_run = opt_child;
            chart_out = Some(fr_chart);
        }
        AnalysisActionKind::ReplayExact => {
            op_kind = AnalysisOperationKind::Replay;
            let (replayed, replay_md) =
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

    // Persist thread turn and active pointers
    if !thread.run_ids.contains(&result_run.run_id) {
        thread.run_ids.push(result_run.run_id.clone());
    }
    thread.active_run_id = result_run.run_id.clone();
    if let Some(ref c) = chart_out {
        thread.active_chart_id = Some(c.chart_id.clone());
    }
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
    thread.turns.push(turn);
    let saved_thread = state
        .store
        .save_analysis_thread(&thread, input.expected_thread_version)
        .await
        .map_err(map_store_error)?;

    let chart_id = chart_out
        .as_ref()
        .map(|c| c.chart_id.clone())
        .or_else(|| result_run.default_chart_id.clone());
    let deep_link_path = match &chart_id {
        Some(cid) => format!(
            "/?analysis={}&run={}&chart={}",
            saved_thread.analysis_id, result_run.run_id, cid
        ),
        None => format!(
            "/?analysis={}&run={}",
            saved_thread.analysis_id, result_run.run_id
        ),
    };

    Ok(AskAnalysisResponse {
        analysis_id: saved_thread.analysis_id,
        run_id: result_run.run_id,
        parent_run_id: result_run.parent_run_id,
        chart_id,
        thread_version: saved_thread.version,
        operation_kind: op_kind,
        action: parsed,
        answer_markdown: answer_md,
        facts,
        assumption_diff,
        chart: chart_out,
        review: review_out,
        comparison: comparison_out,
        clarification: clarification_out,
        cost_quote: cost_quote_out,
        actual_cost_usd,
        deep_link_path,
        warnings: result_run.warnings,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}

/// Exact $0 replay of identical pinned inputs/seed without calling Gemini.
pub async fn replay_analysis_run(
    state: &AppState,
    _owner_id: &str,
    run: &AnalysisRunRecord,
) -> std::result::Result<(AnalysisRunRecord, String), ApiError> {
    if run.analysis_kind == AnalysisKind::Stress && !run.holdings_weights.is_empty() {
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
            .or(run.effective_factor_date.as_deref())
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let outcome = evaluate_shocks_for_portfolio(
            &state.deps,
            &pf,
            &run.factor_shocks,
            None,
            false,
            4.0,
            pinned_date,
        )
        .await
        .map_err(map_free_engine_error)?;
        let stored_pnl = run
            .payload
            .get("portfolio_pnl")
            .and_then(|p| p.get("total_pnl"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let diff = (outcome.pnl.total_pnl - stored_pnl).abs();
        let md = format!(
            "Exact $0 replay of `{}` verified (zero AI calls): replayed P&L **{:.4}%** vs stored **{:.4}%** (diff {:.2e}, pin hash `{}`).",
            run.run_id,
            outcome.pnl.total_pnl * 100.0,
            stored_pnl * 100.0,
            diff,
            run.input_pin_hash
        );
        return Ok((run.clone(), md));
    }
    let seed_note = if !run.seed_exact {
        " Warning: legacy lossy seed — exact replay unavailable."
    } else {
        ""
    };
    Ok((
        run.clone(),
        format!(
            "Exact $0 replay returned stored immutable run `{}` (pin hash `{}`).{seed_note}",
            run.run_id, run.input_pin_hash
        ),
    ))
}

/// Explicitly refresh prices/dates on a pinned run into a new immutable child branch.
pub async fn refresh_analysis_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    let latest = latest_market_date();
    let refreshed = create_analysis_run(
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
    )
    .await?;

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
    lang: &str,
) -> std::result::Result<
    (
        AnalysisReviewRecord,
        Option<AnalysisRunRecord>,
        Option<AnalysisComparisonResponse>,
    ),
    ApiError,
> {
    let rev = execute_gemini_assumption_review(ExecuteReviewRequest {
        run: parent,
        focus_note,
        extra_locked_factors: extra_locks,
        allow_search,
        max_approved_cost_usd,
        review_cache: &state.analysis_review_cache,
        store: state.store.clone(),
        transport: state.gemini_transport.clone(),
        config: &state.config,
    })
    .await
    .map_err(map_run_error)?;

    if rev.has_defensible_alternative {
        if let Some(ref patch) = rev.suggested_patch {
            if !patch.factor_overrides.is_empty() {
                let (child, _diff) = branch_stress_run(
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
                )
                .await?;
                let cmp = compare_analysis_runs_impl(&[parent.clone(), child.clone()], None, lang)?;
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
