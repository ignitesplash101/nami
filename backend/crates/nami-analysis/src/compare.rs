//! Phase 75: Single authoritative server-side comparison and change-attribution engine.
//!
//! Shared by `compare_analyses`, `ask_analysis`, `get_analysis`, `visualize_analysis`,
//! `rerun_analysis`, Nami Web, MCP structured output, accessible tables, text fallbacks,
//! and exports. Never silently reprices runs or conflates holdings attribution with
//! factor attribution or structural volatility shares.

use chrono::Utc;
use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisChartSpec, AnalysisChartType, AnalysisComparisonResponse, AnalysisRunRecord,
    AnalysisRunSummary, AssumptionDiffRow, ChartDataPoint, ChartSeries, ComparisonBreakdownView,
    ComparisonBridgeChartMeta, ComparisonBridgeRow, ComparisonComparability, ComparisonFactorTerm,
    ComparisonMatrixView, ComparisonRankingSummary, ComparisonThresholdRule, MissingCaseOffer,
    PersistedComparisonView, PositionSizingRequest, ThresholdRuleChangeSummary,
    TraceableCalculationRow, TraceableFact, WaterfallBarPoint, ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::portfolio::is_usd_cash_ticker;
use nami_core::universe::factor_by_name;
use serde_json::Value;

use crate::charts::{
    account_shares_by_ticker, build_ranked_holding_waterfall, rank_contributions, split_by_account,
};
use crate::format::{
    build_provenance, format_factor_val, format_money, format_signed_money, make_opaque_id,
    translate_run_amount,
};
use crate::matrix::{
    build_distinguishable_labels_with_ref, build_matched_matrix_with_context,
    build_multi_case_headline_markdown, build_ranking_summary_with_ref, factor_shock_differs,
    holdings_economically_equal, run_net_pnl_pct_and_rep, shocks_economically_equal,
    unset_factor_follows_spy, ThresholdEvalContext,
};
use crate::sizing::compute_feasible_position_size;
use nami_core::errors::NamiError;

#[derive(Debug, Clone)]
pub struct CompareRequestOptions {
    pub display_currency: Option<String>,
    pub top_n: Option<usize>,
    /// `"abs_delta" | "helped_most" | "hurt_most"`
    pub ranking_mode: String,
    /// `"holding" | "factor" | "account"`
    pub group_by: String,
    /// `"direct" | "shapley"`
    pub factor_method: String,
    pub expand_other: bool,
    pub swap: bool,
    pub selected_mark_id: Option<String>,
    pub existing_comparison_id: Option<String>,
    /// Optional explicit reference portfolio run ID honored across matrix & ranking views.
    pub reference_run_id: Option<String>,
    /// `"pairwise" | "multi_case" | "matrix" | "matrix_2x2"` (auto-detected if None)
    pub comparison_mode: Option<String>,
    /// `"smallest_loss" | "largest_loss" | "signed_pnl"`
    pub sort_metric: Option<String>,
    pub asks_why_interaction: bool,
    pub threshold_rules: Vec<ComparisonThresholdRule>,
    pub limit_changes: Vec<ThresholdRuleChangeSummary>,
    pub settings_version: u64,
    pub previous_threshold_rules: Vec<ComparisonThresholdRule>,
    pub previous_settings_version: Option<u64>,
    pub is_preview: bool,
    pub source_comparison_id: Option<String>,
    pub sizing_request: Option<PositionSizingRequest>,
    pub stale_or_missing_run_ids: Vec<String>,
    pub lang: String,
}

impl Default for CompareRequestOptions {
    fn default() -> Self {
        Self {
            display_currency: None,
            top_n: None,
            ranking_mode: "abs_delta".to_string(),
            group_by: "holding".to_string(),
            factor_method: "direct".to_string(),
            expand_other: false,
            swap: false,
            selected_mark_id: None,
            existing_comparison_id: None,
            reference_run_id: None,
            comparison_mode: None,
            sort_metric: None,
            asks_why_interaction: false,
            threshold_rules: Vec::new(),
            limit_changes: Vec::new(),
            settings_version: 1,
            previous_threshold_rules: Vec::new(),
            previous_settings_version: None,
            is_preview: false,
            source_comparison_id: None,
            sizing_request: None,
            stale_or_missing_run_ids: Vec::new(),
            lang: "en".to_string(),
        }
    }
}

/// True when a holding/factor delta is material at display precision (never flags sub-cent
/// re-estimation noise or signed zero as a directional driver or contrarian mover).
fn is_material_delta(delta_pct: f64, delta_reporting: Option<f64>, ccy: &str) -> bool {
    if delta_pct.abs() < 1e-6 {
        return false;
    }
    if let Some(rep) = delta_reporting {
        rep.abs() >= minor_unit(ccy) * 0.5
    } else {
        true
    }
}

fn round_minor(val: f64, ccy: &str) -> f64 {
    if ccy.eq_ignore_ascii_case("JPY") {
        val.round()
    } else {
        (val * 100.0).round() / 100.0
    }
}

fn minor_unit(ccy: &str) -> f64 {
    if ccy.eq_ignore_ascii_case("JPY") {
        1.0
    } else {
        0.01
    }
}

fn run_total_pnl(run: &AnalysisRunRecord) -> Option<f64> {
    run.payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
}

fn run_map_f64(run: &AnalysisRunRecord, field: &str) -> IndexMap<String, f64> {
    let mut out = IndexMap::new();
    if let Some(obj) = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get(field))
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            if let Some(f) = v.as_f64().filter(|x| x.is_finite()) {
                out.insert(k.clone(), f);
            }
        }
    }
    out
}

fn run_nav_in_ccy(run: &AnalysisRunRecord, ccy: &str) -> Option<f64> {
    run.nav_reporting
        .and_then(|n| translate_run_amount(run, n, ccy).map(|(v, _, _)| v))
}

fn build_run_summary(run: &AnalysisRunRecord, ccy: &str) -> AnalysisRunSummary {
    let pnl = run_total_pnl(run);
    let nav_c = run_nav_in_ccy(run, ccy);
    AnalysisRunSummary {
        run_id: run.run_id.clone(),
        analysis_id: run.analysis_id.clone(),
        parent_run_id: run.parent_run_id.clone(),
        branch_label: run.branch_label.clone(),
        operation_kind: run.operation_kind,
        analysis_kind: run.analysis_kind,
        scope_label: run.scope_label.clone(),
        reporting_currency: ccy.to_string(),
        nav_reporting: nav_c,
        headline_metric_label: "Scenario P&L".to_string(),
        headline_pct: pnl,
        headline_reporting: pnl.zip(nav_c).map(|(p, n)| p * n),
        effective_pricing_date: run.effective_pricing_date.clone(),
        effective_fx_date: run.effective_fx_date.clone(),
        effective_factor_date: run.effective_factor_date.clone(),
        holdings_basis: Some(run.holdings_basis.clone()),
        horizon_label: Some(run.horizon_label.clone()),
        model_version: Some(run.model_version.clone()),
        input_pin_hash: Some(run.input_pin_hash.clone()),
        fx_snapshot_id: run.fx_snapshot.as_ref().map(|f| f.snapshot_id.clone()),
        data_complete: run.data_complete,
        excluded_balance_count: run.excluded_balance_count,
        locked_factors: run.locked_factors.clone(),
        created_at: run.created_at,
    }
}

struct ComparabilityContext<'a> {
    baseline: &'a AnalysisRunRecord,
    target: &'a AnalysisRunRecord,
    extra_runs: &'a [AnalysisRunRecord],
    pnl_a: Option<f64>,
    pnl_b: Option<f64>,
    nav_a: Option<f64>,
    nav_b: Option<f64>,
    by_tk_a: &'a IndexMap<String, f64>,
    by_tk_b: &'a IndexMap<String, f64>,
    by_fac_a: &'a IndexMap<String, f64>,
    by_fac_b: &'a IndexMap<String, f64>,
    matrix: Option<&'a ComparisonMatrixView>,
    lang: &'a str,
}

type PositionMeta = (Option<String>, Option<String>);

fn estimate_standalone_return_from_betas(
    run: &AnalysisRunRecord,
    ticker: &str,
    target_shocks: &IndexMap<String, f64>,
) -> Option<f64> {
    let betas = run
        .payload
        .get("ticker_betas_rel")
        .and_then(Value::as_object)?
        .get(ticker)
        .and_then(Value::as_object)?;
    let mut sum = 0.0_f64;
    let mut matched = false;
    for (fk, bval) in betas {
        if let (Some(beta), Some(&sh)) = (bval.as_f64(), target_shocks.get(fk)) {
            sum += beta * sh;
            matched = true;
        }
    }
    if matched {
        Some(sum)
    } else {
        None
    }
}

fn find_counterfactual_asset_return(
    runs: &[AnalysisRunRecord],
    ticker: &str,
    target_shocks: &IndexMap<String, f64>,
) -> Option<f64> {
    for r in runs {
        if shocks_economically_equal(&r.factor_shocks, target_shocks) {
            let w = r.holdings_weights.get(ticker).copied().unwrap_or(0.0);
            if w.abs() > 1e-9 {
                let by_tk = run_map_f64(r, "by_ticker_total");
                if let Some(&c) = by_tk.get(ticker) {
                    return Some(c / w);
                }
            }
        }
    }
    None
}

fn input_difference(
    label: (&str, &str),
    baseline: Option<&str>,
    target: Option<&str>,
    lang: &str,
) -> String {
    let (label, missing) = if lang == "ja" {
        (label.1, "記録なし")
    } else {
        (label.0, "not recorded")
    };
    format!(
        "{label}: {} → {}",
        baseline.unwrap_or(missing),
        target.unwrap_or(missing)
    )
}

fn compute_comparability(ctx: ComparabilityContext<'_>) -> ComparisonComparability {
    let ComparabilityContext {
        baseline,
        target,
        extra_runs,
        pnl_a,
        pnl_b,
        nav_a,
        nav_b,
        by_tk_a,
        by_tk_b,
        by_fac_a,
        by_fac_b,
        matrix,
        lang,
    } = ctx;
    let same_scope = baseline.scope_label == target.scope_label;
    let same_nav = match (nav_a, nav_b) {
        (Some(na), Some(nb)) => (na - nb).abs() <= 1e-4_f64.max(na.abs() * 1e-7),
        (None, None) => true,
        _ => false,
    };
    let same_holdings =
        holdings_economically_equal(&baseline.holdings_weights, &target.holdings_weights);
    let same_shocks = shocks_economically_equal(&baseline.factor_shocks, &target.factor_shocks);
    let same_pricing_date = baseline.effective_pricing_date == target.effective_pricing_date;
    let same_fx_date = baseline.effective_fx_date == target.effective_fx_date;
    let same_factor_date = baseline.effective_factor_date == target.effective_factor_date;
    let same_model_version = baseline.model_version == target.model_version;
    let same_horizon = baseline.horizon_label == target.horizon_label;

    let is_identical_inputs = same_scope
        && same_nav
        && same_holdings
        && same_shocks
        && same_pricing_date
        && same_fx_date
        && same_factor_date
        && same_model_version
        && same_horizon;

    // Distinguish lock-only / label-only differences from economic shock changes
    let mut lock_only_differences = Vec::new();
    let mut locks_a: Vec<String> = baseline
        .locked_factors
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let mut locks_b: Vec<String> = target
        .locked_factors
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    locks_a.sort();
    locks_a.dedup();
    locks_b.sort();
    locks_b.dedup();
    if same_shocks && locks_a != locks_b {
        lock_only_differences.push(if lang == "ja" {
            format!(
                "ロック設定のみ異なります（A: [{}] → B: [{}]、経済ショックは同一）",
                locks_a.join(", "),
                locks_b.join(", ")
            )
        } else {
            format!(
                "Only factor locks differ (A: [{}] → B: [{}]; economic shocks are identical).",
                locks_a.join(", "),
                locks_b.join(", ")
            )
        });
    }

    let mut diffs = Vec::new();
    if !same_scope {
        diffs.push(if lang == "ja" {
            format!(
                "ポートフォリオ対象が異なります: {} → {}",
                baseline.scope_label, target.scope_label
            )
        } else {
            format!(
                "Scope differs: {} → {}",
                baseline.scope_label, target.scope_label
            )
        });
    }
    if !same_nav {
        diffs.push(if lang == "ja" {
            "基準NAVが異なります（規模効果とリターン変化を分離表示）".to_string()
        } else {
            "Pinned NAV differs between baseline and target (size effect separated from return change)."
                .to_string()
        });
    }
    if !same_holdings {
        if same_shocks {
            diffs.push(if lang == "ja" {
                "保有構成比・ポジションのみ変更（市場ショック前提は同一）".to_string()
            } else {
                "Only portfolio positions changed (all market shocks are identical).".to_string()
            });
        } else {
            diffs.push(if lang == "ja" {
                "保有構成と市場ショック前提の両方が異なります（配分効果・ショック効果・交互作用を分離表示）".to_string()
            } else {
                "Both portfolio holdings and market shock assumptions differ (allocation, shock, and interaction separated)."
                    .to_string()
            });
        }
    }
    if !same_pricing_date {
        diffs.push(input_difference(
            ("Pricing date differs", "価格基準日が異なります"),
            baseline.effective_pricing_date.as_deref(),
            target.effective_pricing_date.as_deref(),
            lang,
        ));
    }
    if !same_fx_date {
        diffs.push(input_difference(
            ("FX date differs", "為替基準日が異なります"),
            baseline.effective_fx_date.as_deref(),
            target.effective_fx_date.as_deref(),
            lang,
        ));
    }
    if !same_factor_date {
        diffs.push(input_difference(
            ("Factor date differs", "ファクター基準日が異なります"),
            baseline.effective_factor_date.as_deref(),
            target.effective_factor_date.as_deref(),
            lang,
        ));
    }
    if !same_model_version {
        diffs.push(input_difference(
            ("Model version differs", "モデルバージョンが異なります"),
            Some(&baseline.model_version),
            Some(&target.model_version),
            lang,
        ));
    }
    if !same_horizon {
        diffs.push(input_difference(
            ("Horizon differs", "想定期間が異なります"),
            Some(&baseline.horizon_label),
            Some(&target.horizon_label),
            lang,
        ));
    }

    // Phase 76: ONLY true when economic factor shocks ACTUALLY changed and everything else stayed fixed!
    let only_shocks_changed = !same_shocks
        && same_scope
        && same_nav
        && same_holdings
        && same_pricing_date
        && same_fx_date
        && same_factor_date
        && same_model_version
        && same_horizon;

    // NAV size vs return decomposition when NAV differs
    let (nav_size_eff, ret_change_eff, common_nav_delta) = match (pnl_a, pnl_b, nav_a, nav_b) {
        (Some(pa), Some(pb), Some(na), Some(nb)) if !same_nav => {
            let size_eff = pa * (nb - na);
            let ret_eff = (pb - pa) * nb;
            let common_delta = (pb - pa) * na;
            (Some(size_eff), Some(ret_eff), Some(common_delta))
        }
        _ => (None, None, None),
    };

    // Phase 76 economically valid allocation / shock / interaction decomposition:
    // NEVER substitute 0.0 as the standalone asset return of an absent/exited holding!
    let mut attribution_status = "exact".to_string();
    let mut model_drift_pct: Option<f64> = None;
    let mut unknown_return_tickers: Vec<String> = Vec::new();
    let reference_book_label = Some(baseline.branch_label.clone());
    let reference_scenario_label = Some(baseline.branch_label.clone());

    let (alloc_eff, shock_eff, inter_res) = if !same_holdings && pnl_a.is_some() && pnl_b.is_some()
    {
        let total_d = pnl_b.unwrap_or(0.0) - pnl_a.unwrap_or(0.0);
        if same_shocks {
            // Identical economic shocks => shock effect = 0 and position-by-shock interaction = 0
            // for BOTH full exits (A -> E) and restores/entries (E -> A). Preserve any tiny
            // model re-estimation drift on untouched common holdings separately.
            let mut keys: Vec<String> = baseline
                .holdings_weights
                .keys()
                .chain(target.holdings_weights.keys())
                .cloned()
                .collect();
            keys.sort();
            keys.dedup();
            let mut alloc_sum = 0.0_f64;
            let mut drift_sum = 0.0_f64;
            for k in keys {
                let wa = baseline.holdings_weights.get(&k).copied().unwrap_or(0.0);
                let wb = target.holdings_weights.get(&k).copied().unwrap_or(0.0);
                let ca = by_tk_a.get(&k).copied();
                let cb = by_tk_b.get(&k).copied();
                let ra: Option<f64> = if wa.abs() > 1e-9 {
                    ca.map(|c| c / wa)
                        .or_else(|| is_usd_cash_ticker(&k).then_some(0.0))
                } else {
                    None
                };
                let rb: Option<f64> = if wb.abs() > 1e-9 {
                    cb.map(|c| c / wb)
                        .or_else(|| is_usd_cash_ticker(&k).then_some(0.0))
                } else {
                    None
                };
                match (ra, rb) {
                    (Some(r_a), Some(r_b)) => {
                        alloc_sum += (wb - wa) * r_a;
                        drift_sum += wb * (r_b - r_a);
                    }
                    (Some(r_a), None) => {
                        // Full exit under identical shocks: absent side's standalone return == r_a
                        alloc_sum += (wb - wa) * r_a;
                    }
                    (None, Some(r_b)) => {
                        // Full entry/restore under identical shocks: absent side's standalone return == r_b
                        alloc_sum += (wb - wa) * r_b;
                    }
                    (None, None) => {
                        if (wb - wa).abs() > 1e-7 && !is_usd_cash_ticker(&k) {
                            unknown_return_tickers.push(k);
                        }
                    }
                }
            }
            if drift_sum.abs() > 1e-12 {
                model_drift_pct = Some(drift_sum);
            }
            if !unknown_return_tickers.is_empty() {
                attribution_status = "partial".to_string();
            }
            (Some(alloc_sum), Some(0.0), Some(0.0))
        } else if let Some(inter) = matrix.and_then(|m| m.interaction.as_ref()) {
            // Exact 4-cell matrix counterfactuals exist! Use exact C-A, B-A, (D-B)-(C-A) when
            // baseline/target match the diagonal A -> D or D -> A of the 2×2 matrix.
            let cell_id = |r: usize, c: usize| -> Option<&str> {
                matrix.and_then(|m| {
                    m.cells
                        .iter()
                        .find(|x| x.row_idx == r && x.col_idx == c)
                        .and_then(|x| x.run_id.as_deref())
                })
            };
            if cell_id(0, 0) == Some(baseline.run_id.as_str())
                && cell_id(1, 1) == Some(target.run_id.as_str())
            {
                (
                    Some(inter.trim_under_col0_pct),
                    Some(inter.shock_under_row0_pct),
                    Some(inter.delta_pct),
                )
            } else if cell_id(1, 1) == Some(baseline.run_id.as_str())
                && cell_id(0, 0) == Some(target.run_id.as_str())
            {
                (
                    Some(-inter.trim_under_col1_pct),
                    Some(-inter.shock_under_row1_pct),
                    Some(inter.delta_pct),
                )
            } else {
                // Off-diagonal or partial mixed pair (e.g., B vs C): resolve standalone returns
                // using pinned counterfactuals in extra_runs or stored betas; NEVER substitute 0.0!
                compute_mixed_holdings_bridge(
                    baseline,
                    target,
                    extra_runs,
                    by_tk_a,
                    by_tk_b,
                    total_d,
                    &mut attribution_status,
                    &mut unknown_return_tickers,
                )
            }
        } else {
            compute_mixed_holdings_bridge(
                baseline,
                target,
                extra_runs,
                by_tk_a,
                by_tk_b,
                total_d,
                &mut attribution_status,
                &mut unknown_return_tickers,
            )
        }
    } else {
        (None, None, None)
    };

    let can_decompose_holdings =
        pnl_a.is_some() && pnl_b.is_some() && (!by_tk_a.is_empty() || !by_tk_b.is_empty());
    let can_decompose_factors =
        pnl_a.is_some() && pnl_b.is_some() && (!by_fac_a.is_empty() || !by_fac_b.is_empty());
    let unavailable_reason = if !can_decompose_holdings && !can_decompose_factors {
        attribution_status = "unavailable".to_string();
        Some(if lang == "ja" {
            "いずれかのランに銘柄別・ファクター別の寄与データが存在しないため、詳細な要因分解を作成できません。同一モデルで揃えた再実行をお勧めします。".to_string()
        } else {
            "One or both runs lack recorded holding/factor attribution arrays; run an aligned rerun on the current engine to inspect full bridge attribution.".to_string()
        })
    } else if !unknown_return_tickers.is_empty() {
        Some(if lang == "ja" {
            format!(
                "未保有側での単独リターンが観測されていない銘柄（{}）があるため、配分・ショック分解は一部不完全です。不足する対照ケースの計算をお勧めします。",
                unknown_return_tickers.join(", ")
            )
        } else {
            format!(
                "Standalone return under the other shock regime is unobserved for {}; run the missing matched counterfactual to complete exact allocation-vs-shock attribution.",
                unknown_return_tickers.join(", ")
            )
        })
    } else {
        None
    };

    ComparisonComparability {
        only_shocks_changed,
        same_shocks,
        is_identical_inputs,
        same_scope,
        same_nav,
        same_holdings,
        same_pricing_date,
        same_fx_date,
        same_factor_date,
        same_model_version,
        same_horizon,
        nav_baseline_reporting: nav_a,
        nav_target_reporting: nav_b,
        nav_size_effect_reporting: nav_size_eff,
        return_change_effect_reporting: ret_change_eff,
        common_nav_delta_reporting: common_nav_delta,
        allocation_effect_pct: alloc_eff,
        shock_effect_pct: shock_eff,
        interaction_residual_pct: inter_res,
        model_drift_pct,
        attribution_status,
        reference_book_label,
        reference_scenario_label,
        unknown_return_tickers,
        lock_only_differences,
        differences: diffs,
        can_decompose_holdings,
        can_decompose_factors,
        unavailable_reason,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_mixed_holdings_bridge(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    by_tk_a: &IndexMap<String, f64>,
    by_tk_b: &IndexMap<String, f64>,
    total_d: f64,
    attribution_status: &mut String,
    unknown_return_tickers: &mut Vec<String>,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    let mut keys: Vec<String> = baseline
        .holdings_weights
        .keys()
        .chain(target.holdings_weights.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();

    let mut alloc_sum = 0.0_f64;
    let mut shock_sum = 0.0_f64;
    for k in keys {
        let wa = baseline.holdings_weights.get(&k).copied().unwrap_or(0.0);
        let wb = target.holdings_weights.get(&k).copied().unwrap_or(0.0);
        let ca = by_tk_a.get(&k).copied();
        let cb = by_tk_b.get(&k).copied();
        let ra = if wa.abs() > 1e-9 {
            ca.map(|c| c / wa)
                .or_else(|| is_usd_cash_ticker(&k).then_some(0.0))
        } else if is_usd_cash_ticker(&k) {
            Some(0.0)
        } else {
            find_counterfactual_asset_return(extra_runs, &k, &baseline.factor_shocks).or_else(
                || estimate_standalone_return_from_betas(target, &k, &baseline.factor_shocks),
            )
        };
        let rb = if wb.abs() > 1e-9 {
            cb.map(|c| c / wb)
                .or_else(|| is_usd_cash_ticker(&k).then_some(0.0))
        } else if is_usd_cash_ticker(&k) {
            Some(0.0)
        } else {
            find_counterfactual_asset_return(extra_runs, &k, &target.factor_shocks).or_else(|| {
                estimate_standalone_return_from_betas(baseline, &k, &target.factor_shocks)
            })
        };
        match (ra, rb) {
            (Some(r_a), Some(r_b)) => {
                alloc_sum += (wb - wa) * r_a;
                shock_sum += wa * (r_b - r_a);
            }
            _ => {
                if (wb - wa).abs() > 1e-7 || wa.abs() > 1e-7 || wb.abs() > 1e-7 {
                    unknown_return_tickers.push(k);
                }
            }
        }
    }
    if !unknown_return_tickers.is_empty() {
        *attribution_status = "partial".to_string();
        return (None, None, None);
    }
    let inter = total_d - alloc_sum - shock_sum;
    (Some(alloc_sum), Some(shock_sum), Some(inter))
}

fn sort_comparison_rows(rows: &mut [ComparisonBridgeRow], ranking_mode: &str) {
    match ranking_mode {
        "helped_most" => rows.sort_by(|a, b| {
            b.delta_pct
                .total_cmp(&a.delta_pct)
                .then_with(|| a.key.cmp(&b.key))
        }),
        "hurt_most" => rows.sort_by(|a, b| {
            a.delta_pct
                .total_cmp(&b.delta_pct)
                .then_with(|| a.key.cmp(&b.key))
        }),
        _ => rows.sort_by(|a, b| {
            b.delta_pct
                .abs()
                .total_cmp(&a.delta_pct.abs())
                .then_with(|| a.key.cmp(&b.key))
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_breakdown_view(
    kind: &str,
    label: String,
    method_note: String,
    sign_explanation: String,
    ranking_mode: &str,
    top_n: Option<usize>,
    expand_other: bool,
    mut all_rows: Vec<ComparisonBridgeRow>,
    total_delta_pct: f64,
    total_delta_reporting: Option<f64>,
    ccy: &str,
    lang: &str,
) -> ComparisonBreakdownView {
    // Flag contrarian movers ONLY when BOTH portfolio net change and this row's delta
    // exceed display materiality (suppressing sub-cent noise without dropping rows from audit trail).
    for r in &mut all_rows {
        r.contrarian = is_material_delta(total_delta_pct, total_delta_reporting, ccy)
            && is_material_delta(r.delta_pct, r.delta_reporting, ccy)
            && (r.delta_pct.signum() != total_delta_pct.signum());
    }
    sort_comparison_rows(&mut all_rows, ranking_mode);

    let sum_pct: f64 = all_rows.iter().map(|r| r.delta_pct).sum();
    let sum_rep: Option<f64> =
        if all_rows.iter().all(|r| r.delta_reporting.is_some()) && !all_rows.is_empty() {
            Some(all_rows.iter().filter_map(|r| r.delta_reporting).sum())
        } else if all_rows.is_empty() {
            total_delta_reporting.map(|_| 0.0)
        } else {
            None
        };

    let residual_pct = total_delta_pct - sum_pct;
    let residual_rep = match (total_delta_reporting, sum_rep) {
        (Some(tot), Some(s)) => Some(tot - s),
        _ => None,
    };

    // Build top-N + explicit Other rollup (when top_n limits rows and !expand_other)
    let mut display_rows: Vec<ComparisonBridgeRow> = Vec::new();
    let mut other_count = 0usize;
    let mut other_delta_pct = 0.0_f64;
    let mut other_delta_rep: Option<f64> = None;

    if let Some(n) = top_n.filter(|&k| k > 0 && k < all_rows.len()) {
        if expand_other {
            display_rows = all_rows.clone();
            let tail = &all_rows[n..];
            other_count = tail.len();
            other_delta_pct = tail.iter().map(|r| r.delta_pct).sum();
            if tail.iter().all(|r| r.delta_reporting.is_some()) {
                other_delta_rep = Some(tail.iter().filter_map(|r| r.delta_reporting).sum());
            }
        } else {
            display_rows.extend(all_rows[..n].iter().cloned());
            let tail: Vec<ComparisonBridgeRow> = all_rows[n..].to_vec();
            other_count = tail.len();
            let other_a_pct: f64 = tail.iter().map(|r| r.baseline_pct).sum();
            let other_b_pct: f64 = tail.iter().map(|r| r.target_pct).sum();
            other_delta_pct = tail.iter().map(|r| r.delta_pct).sum();
            let other_a_rep = tail
                .iter()
                .all(|r| r.baseline_reporting.is_some())
                .then(|| tail.iter().filter_map(|r| r.baseline_reporting).sum());
            let other_b_rep = tail
                .iter()
                .all(|r| r.target_reporting.is_some())
                .then(|| tail.iter().filter_map(|r| r.target_reporting).sum());
            other_delta_rep = tail
                .iter()
                .all(|r| r.delta_reporting.is_some())
                .then(|| tail.iter().filter_map(|r| r.delta_reporting).sum());
            let other_w_a = tail
                .iter()
                .all(|r| r.baseline_weight.is_some())
                .then(|| tail.iter().filter_map(|r| r.baseline_weight).sum());
            let other_w_b = tail
                .iter()
                .all(|r| r.target_weight.is_some())
                .then(|| tail.iter().filter_map(|r| r.target_weight).sum());
            let other_label = if lang == "ja" {
                format!("その他（{other_count}件）")
            } else {
                format!("Other ({other_count})")
            };
            let other_contrarian = total_delta_pct.abs() > 1e-8
                && other_delta_pct.abs() > 1e-8
                && (other_delta_pct.signum() != total_delta_pct.signum());
            display_rows.push(ComparisonBridgeRow {
                id: "__other__".to_string(),
                key: "__other__".to_string(),
                label: other_label,
                group_kind: "other".to_string(),
                baseline_pct: other_a_pct,
                target_pct: other_b_pct,
                delta_pct: other_delta_pct,
                baseline_reporting: other_a_rep,
                target_reporting: other_b_rep,
                delta_reporting: other_delta_rep,
                baseline_weight: other_w_a,
                target_weight: other_w_b,
                status: "other_rollup".to_string(),
                contrarian: other_contrarian,
                account: None,
                instrument_id: None,
                risk_proxy: None,
                factor_terms: Vec::new(),
                children_count: Some(other_count),
                children: tail,
            });
        }
    } else {
        display_rows = all_rows.clone();
    }

    // Keep residual strictly separate from Other when non-trivial
    if residual_pct.abs() > 1e-7 || residual_rep.is_some_and(|r| r.abs() >= minor_unit(ccy) * 0.5) {
        display_rows.push(ComparisonBridgeRow {
            id: "__residual__".to_string(),
            key: "__residual__".to_string(),
            label: if lang == "ja" {
                "残差・相互作用".to_string()
            } else {
                "Residual / Interaction".to_string()
            },
            group_kind: "residual".to_string(),
            baseline_pct: 0.0,
            target_pct: 0.0,
            delta_pct: residual_pct,
            baseline_reporting: Some(0.0),
            target_reporting: Some(0.0),
            delta_reporting: residual_rep,
            baseline_weight: None,
            target_weight: None,
            status: "residual".to_string(),
            contrarian: false,
            account: None,
            instrument_id: None,
            risk_proxy: None,
            factor_terms: Vec::new(),
            children_count: None,
            children: Vec::new(),
        });
    }

    // Display rounding reconciliation check (kept strictly separate from Other)
    let rounding_residual_reporting = total_delta_reporting.and_then(|tot_rep| {
        if !display_rows.iter().all(|r| r.delta_reporting.is_some()) {
            return None;
        }
        let rounded_tot = round_minor(tot_rep, ccy);
        let sum_rounded: f64 = display_rows
            .iter()
            .filter_map(|r| r.delta_reporting)
            .map(|v| round_minor(v, ccy))
            .sum();
        let diff = round_minor(rounded_tot - sum_rounded, ccy);
        if diff.abs() >= minor_unit(ccy) * 0.5 {
            Some(diff)
        } else {
            Some(0.0)
        }
    });

    if let Some(rr) = rounding_residual_reporting {
        if rr.abs() >= minor_unit(ccy) * 0.5 {
            display_rows.push(ComparisonBridgeRow {
                id: "__rounding__".to_string(),
                key: "__rounding__".to_string(),
                label: if lang == "ja" {
                    "表示丸め差".to_string()
                } else {
                    "Display rounding".to_string()
                },
                group_kind: "rounding".to_string(),
                baseline_pct: 0.0,
                target_pct: 0.0,
                delta_pct: 0.0,
                baseline_reporting: None,
                target_reporting: None,
                delta_reporting: Some(rr),
                baseline_weight: None,
                target_weight: None,
                status: "rounding".to_string(),
                contrarian: false,
                account: None,
                instrument_id: None,
                risk_proxy: None,
                factor_terms: Vec::new(),
                children_count: None,
                children: Vec::new(),
            });
        }
    }

    let full_sum_pct = sum_pct + residual_pct;
    let reconciled_pct = (full_sum_pct - total_delta_pct).abs() <= 1e-8;
    let reconciled_rep = match (total_delta_reporting, sum_rep, residual_rep) {
        (Some(tot), Some(s), Some(res)) => ((s + res) - tot).abs() <= minor_unit(ccy) + 1e-6,
        _ => true,
    };

    ComparisonBreakdownView {
        kind: kind.to_string(),
        label,
        method_note,
        ranking_mode: ranking_mode.to_string(),
        top_n,
        rows: display_rows,
        all_rows,
        sum_delta_pct: sum_pct,
        sum_delta_reporting: sum_rep,
        residual_pct,
        residual_reporting: residual_rep,
        rounding_residual_reporting,
        reconciled: reconciled_pct && reconciled_rep,
        other_count,
        other_delta_pct,
        other_delta_reporting: other_delta_rep,
        sign_explanation,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_change_waterfall_chart(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    comparison_id: &str,
    breakdown: &ComparisonBreakdownView,
    comparability: &ComparisonComparability,
    pnl_a: f64,
    pnl_b: f64,
    nav_a: Option<f64>,
    nav_b: Option<f64>,
    has_shapley: bool,
    active_group_by: &str,
    active_factor_method: Option<&str>,
    expand_other: bool,
    selected_mark_id: Option<&str>,
    ccy: &str,
    lang: &str,
) -> AnalysisChartSpec {
    let delta_pct = pnl_b - pnl_a;
    let rep_a = nav_a.map(|n| pnl_a * n);
    let rep_b = nav_b.map(|n| pnl_b * n);
    let rep_delta = match (rep_a, rep_b) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };

    let direction_note = if lang == "ja" {
        "+（緑）= 損失縮小 / 改善 · −（赤）= 損失拡大 / 悪化 · ↕ = 全体と逆方向の動き".to_string()
    } else {
        "+ (green) = smaller loss / better · − (red) = deeper loss / worse · ↕ = moved opposite to net change"
            .to_string()
    };

    let mut bars: Vec<WaterfallBarPoint> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut min_v = 0.0_f64.min(pnl_a).min(pnl_b);
    let mut max_v = 0.0_f64.max(pnl_a).max(pnl_b);

    // Anchor Bar 0: Baseline Case A
    let base_lbl = if lang == "ja" {
        format!("基準 A: {}", baseline.branch_label)
    } else {
        format!("Baseline A: {}", baseline.branch_label)
    };
    bars.push(WaterfallBarPoint {
        id: format!("anchor_a:{}", baseline.run_id),
        label: base_lbl.clone(),
        start_pct: 0.0,
        end_pct: pnl_a,
        delta_pct: pnl_a,
        delta_reporting: rep_a,
        market_pnl_pct: None,
        fx_pnl_pct: None,
        cross_pnl_pct: None,
        is_residual: false,
        is_total: true,
        is_proxy: false,
        is_other: false,
        other_count: None,
        contrarian: false,
        baseline_pct: Some(pnl_a),
        target_pct: None,
        baseline_reporting: rep_a,
        target_reporting: None,
        status: Some("baseline".to_string()),
        warning: None,
    });
    table_rows.push(vec![
        base_lbl,
        rep_a
            .map(|v| format_signed_money(v, ccy))
            .unwrap_or_else(|| "—".to_string()),
        "—".to_string(),
        "—".to_string(),
        format!("{:+.2}%", pnl_a * 100.0),
        if lang == "ja" {
            "基準".to_string()
        } else {
            "Baseline".to_string()
        },
    ]);

    // Step bars: A -> B deltas
    let mut running = pnl_a;
    for row in &breakdown.rows {
        if row.group_kind == "rounding" {
            table_rows.push(vec![
                row.label.clone(),
                "—".to_string(),
                "—".to_string(),
                row.delta_reporting
                    .map(|v| format_signed_money(v, ccy))
                    .unwrap_or_else(|| "—".to_string()),
                "0.00 pp".to_string(),
                if lang == "ja" {
                    "表示丸め".to_string()
                } else {
                    "Rounding".to_string()
                },
            ]);
            continue;
        }
        let start = running;
        let end = running + row.delta_pct;
        running = end;
        min_v = min_v.min(start).min(end);
        max_v = max_v.max(start).max(end);

        bars.push(WaterfallBarPoint {
            id: row.id.clone(),
            label: row.label.clone(),
            start_pct: start,
            end_pct: end,
            delta_pct: row.delta_pct,
            delta_reporting: row.delta_reporting,
            market_pnl_pct: None,
            fx_pnl_pct: None,
            cross_pnl_pct: None,
            is_residual: row.group_kind == "residual",
            is_total: false,
            is_proxy: row.risk_proxy.is_some(),
            is_other: row.group_kind == "other",
            other_count: row.children_count,
            contrarian: row.contrarian,
            baseline_pct: Some(row.baseline_pct),
            target_pct: Some(row.target_pct),
            baseline_reporting: row.baseline_reporting,
            target_reporting: row.target_reporting,
            status: Some(row.status.clone()),
            warning: if row.contrarian {
                Some(if lang == "ja" {
                    "全体と逆方向".to_string()
                } else {
                    "Opposite to net change".to_string()
                })
            } else {
                None
            },
        });

        let is_mat = is_material_delta(row.delta_pct, row.delta_reporting, ccy);
        let dir_lbl = if is_mat && row.delta_pct > 0.0 {
            if lang == "ja" {
                "改善 (+)"
            } else {
                "Helped (+)"
            }
        } else if is_mat && row.delta_pct < 0.0 {
            if row.contrarian {
                if lang == "ja" {
                    "悪化・逆方向 (−)"
                } else {
                    "Hurt · offset (−)"
                }
            } else if lang == "ja" {
                "悪化 (−)"
            } else {
                "Hurt (−)"
            }
        } else if lang == "ja" {
            "変化なし"
        } else {
            "Unchanged"
        };

        table_rows.push(vec![
            row.label.clone(),
            row.baseline_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.2}%", row.baseline_pct * 100.0)),
            row.target_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.2}%", row.target_pct * 100.0)),
            row.delta_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", row.delta_pct * 100.0)),
            format!("{:+.4} pp", row.delta_pct * 100.0),
            dir_lbl.to_string(),
        ]);
    }

    // Anchor Final Bar: Target Case B
    let target_lbl = if lang == "ja" {
        format!("対象 B: {}", target.branch_label)
    } else {
        format!("Target B: {}", target.branch_label)
    };
    bars.push(WaterfallBarPoint {
        id: format!("anchor_b:{}", target.run_id),
        label: target_lbl.clone(),
        start_pct: 0.0,
        end_pct: pnl_b,
        delta_pct: pnl_b,
        delta_reporting: rep_b,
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
        target_pct: Some(pnl_b),
        baseline_reporting: None,
        target_reporting: rep_b,
        status: Some("target".to_string()),
        warning: None,
    });
    table_rows.push(vec![
        target_lbl,
        "—".to_string(),
        rep_b
            .map(|v| format_signed_money(v, ccy))
            .unwrap_or_else(|| "—".to_string()),
        rep_delta
            .map(|v| format_signed_money(v, ccy))
            .unwrap_or_else(|| format!("{:+.4} pp", delta_pct * 100.0)),
        format!("{:+.4} pp", delta_pct * 100.0),
        if delta_pct > 1e-9 {
            if lang == "ja" {
                "合計: 改善"
            } else {
                "Net: Improved"
            }
        } else if delta_pct < -1e-9 {
            if lang == "ja" {
                "合計: 悪化"
            } else {
                "Net: Worsened"
            }
        } else if lang == "ja" {
            "合計: 変化なし"
        } else {
            "Net: Unchanged"
        }
        .to_string(),
    ]);

    // Also include multi-run comparison series points (for 2-4 run overview compatibility)
    let mut series_pts = Vec::new();
    let mut all_cases: Vec<&AnalysisRunRecord> = vec![baseline, target];
    for r in extra_runs {
        if !all_cases.iter().any(|x| x.run_id == r.run_id) {
            all_cases.push(r);
        }
    }
    for (idx, r) in all_cases.iter().enumerate() {
        let p = run_total_pnl(r).unwrap_or(0.0);
        let n = run_nav_in_ccy(r, ccy);
        let amt = n.map(|nv| p * nv);
        let d_pp = (p - pnl_a) * 100.0;
        series_pts.push(ChartDataPoint {
            id: r.run_id.clone(),
            label: r.branch_label.clone(),
            value: p,
            secondary_value: amt,
            pct_value: Some(p),
            category: Some(if idx == 0 {
                "baseline".to_string()
            } else {
                "branch".to_string()
            }),
            color_role: if idx == 0 {
                "reference"
            } else if p >= pnl_a {
                "gain"
            } else {
                "loss"
            }
            .to_string(),
            detail: Some(format!(
                "{:+.2}%{} ({:+.2} pp vs A)",
                p * 100.0,
                amt.map(|a| format!(" / {}", format_signed_money(a, ccy)))
                    .unwrap_or_default(),
                d_pp
            )),
            infeasible: false,
            is_reference: idx == 0,
        });
    }

    let other_children = breakdown
        .rows
        .iter()
        .find(|r| r.group_kind == "other")
        .map(|r| r.children.clone())
        .unwrap_or_else(|| {
            if let Some(n) = breakdown.top_n.filter(|&k| k < breakdown.all_rows.len()) {
                breakdown.all_rows[n..].to_vec()
            } else {
                Vec::new()
            }
        });

    let tab_param = if active_group_by == "factor" {
        "factors"
    } else {
        "holdings"
    };
    let mut deep_link_path = format!(
        "/?analysis={}&cmp={}&base={}&target={}&ccy={}&cmp_tab={}",
        target.analysis_id, comparison_id, baseline.run_id, target.run_id, ccy, tab_param
    );
    if let Some(fm) = active_factor_method.filter(|m| *m == "shapley") {
        deep_link_path.push_str(&format!("&cmp_fm={fm}"));
    }
    if expand_other {
        deep_link_path.push_str("&expand=1");
    }
    if let Some(m) = selected_mark_id.filter(|s| !s.trim().is_empty()) {
        deep_link_path.push_str(&format!("&mark={m}"));
    }

    let chart_id = make_opaque_id(
        "ch",
        &format!(
            "cmp:{}:{}:{}:{}:{}",
            baseline.run_id, target.run_id, active_group_by, ccy, expand_other
        ),
    );
    let title = if active_group_by == "factor" {
        if lang == "ja" {
            format!("変化ブリッジ（ファクター別 · {ccy}）")
        } else {
            format!("Change Bridge by Factor ({ccy})")
        }
    } else if lang == "ja" {
        format!("変化ブリッジ（銘柄別 A → B · {ccy}）")
    } else {
        format!("Change Bridge by Holding (A → B · {ccy})")
    };

    let subtitle = format!(
        "{} → {} · Δ {:+.4} pp{}",
        baseline.branch_label,
        target.branch_label,
        delta_pct * 100.0,
        rep_delta
            .map(|d| format!(" ({})", format_signed_money(d, ccy)))
            .unwrap_or_default()
    );

    let prov = build_provenance(
        target,
        ccy,
        !target.reporting_currency.eq_ignore_ascii_case(ccy),
    );
    let mut compared_ids = vec![baseline.run_id.clone(), target.run_id.clone()];
    for r in extra_runs {
        if !compared_ids.contains(&r.run_id) {
            compared_ids.push(r.run_id.clone());
        }
    }

    AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: target.run_id.clone(),
        compared_run_ids: compared_ids.clone(),
        chart_type: AnalysisChartType::ScenarioComparison,
        title,
        subtitle,
        language: lang.to_string(),
        reporting_currency: ccy.to_string(),
        units: "pct_and_reporting".to_string(),
        value_domain: [min_v.min(-0.01) * 1.15, max_v.max(0.01) * 1.15],
        aggregation: if active_group_by == "factor" {
            format!(
                "change_bridge_factor_{}",
                active_factor_method.unwrap_or("direct")
            )
        } else {
            "change_bridge_holding".to_string()
        },
        precision: 2,
        ordering: breakdown.ranking_mode.clone(),
        color_semantics: "change_waterfall".to_string(),
        selected_id: selected_mark_id.map(str::to_string),
        series: vec![ChartSeries {
            id: "branch_comparison".to_string(),
            label: if lang == "ja" {
                "シナリオ損益".to_string()
            } else {
                "Scenario P&L".to_string()
            },
            unit: "pct".to_string(),
            color_role: "accent".to_string(),
            points: series_pts,
        }],
        waterfall_bars: bars,
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: Some(Box::new(ComparisonBridgeChartMeta {
            comparison_id: comparison_id.to_string(),
            baseline_run_id: baseline.run_id.clone(),
            target_run_id: target.run_id.clone(),
            baseline_label: baseline.branch_label.clone(),
            target_label: target.branch_label.clone(),
            baseline_pnl_pct: pnl_a,
            target_pnl_pct: pnl_b,
            delta_pnl_pct: delta_pct,
            baseline_pnl_reporting: rep_a,
            target_pnl_reporting: rep_b,
            delta_pnl_reporting: rep_delta,
            active_group_by: active_group_by.to_string(),
            active_factor_method: active_factor_method.map(str::to_string),
            direction_note,
            other_expanded: expand_other,
            other_children,
            has_shapley,
            only_shocks_changed: comparability.only_shocks_changed,
            comparison_mode: None,
            ordered_run_ids: compared_ids.clone(),
            reference_run_id: None,
            matrix: None,
            ranking: None,
            threshold_evaluation: None,
            position_sizing: None,
            missing_case_offers: Vec::new(),
        })),
        table_columns: vec![
            if lang == "ja" {
                "項目".into()
            } else {
                "Item".into()
            },
            format!("{} ({ccy})", if lang == "ja" { "基準 A" } else { "Case A" }),
            format!("{} ({ccy})", if lang == "ja" { "対象 B" } else { "Case B" }),
            format!(
                "{} ({ccy})",
                if lang == "ja" {
                    "変化 (B − A)"
                } else {
                    "Change (B − A)"
                }
            ),
            if lang == "ja" {
                "差分 (pp)".into()
            } else {
                "Delta (pp)".into()
            },
            if lang == "ja" {
                "方向".into()
            } else {
                "Direction".into()
            },
        ],
        table_rows,
        warnings: target.warnings.clone(),
        data_requirement: comparability.unavailable_reason.clone(),
        provenance: prov,
        deep_link_path,
    }
}

/// Phase 76 N-run comparison entry point: resolves the full ordered run set (preserving click
/// order independently from sorted ranking and canonical 2×2 matrix matching), picks the right
/// active bridge pair (runner-up -> winner for multi-case ranking, or matched pair for 2×2),
/// and produces one reconciled response for Web, HTTP, MCP, Widget, Markdown, and exports.
pub fn compute_comparison_set(
    runs: &[AnalysisRunRecord],
    explicit_baseline_id: Option<&str>,
    explicit_target_id: Option<&str>,
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, NamiError> {
    if runs.len() < 2 {
        return Err(NamiError::Validation(
            "At least two runs are required to compute a comparison.".to_string(),
        ));
    }
    // Preserve caller click order verbatim (deduplicating identical IDs only if >2 items)
    let mut deduped: Vec<AnalysisRunRecord> = Vec::with_capacity(runs.len());
    if runs.len() == 2 && runs[0].run_id == runs[1].run_id {
        // Explicit self-compare A vs A
        deduped.push(runs[0].clone());
        deduped.push(runs[1].clone());
    } else {
        for r in runs {
            if !deduped.iter().any(|x| x.run_id == r.run_id) {
                deduped.push(r.clone());
            }
        }
        if deduped.len() == 1 {
            // Duplicate single run passed -> self-compare
            deduped.push(deduped[0].clone());
        }
    }

    let lang = if opts.lang == "ja" { "ja" } else { "en" };
    let ccy = opts
        .display_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| {
            deduped
                .last()
                .map(|r| r.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string())
        });

    let sort_metric = opts
        .sort_metric
        .as_deref()
        .unwrap_or("smallest_loss")
        .to_string();
    let ref_id = opts.reference_run_id.as_deref();
    let ranking = if deduped.len() >= 2 && deduped[0].run_id != deduped[1].run_id {
        build_ranking_summary_with_ref(&deduped, ref_id, &ccy, &sort_metric, lang)
    } else {
        None
    };
    let eval_ctx = ThresholdEvalContext {
        limit_changes: &opts.limit_changes,
        settings_version: opts.settings_version.max(1),
        is_preview: opts.is_preview,
        can_undo: opts.previous_settings_version.is_some()
            && opts.previous_threshold_rules != opts.threshold_rules,
    };
    let matrix = build_matched_matrix_with_context(
        &deduped,
        ref_id,
        &opts.threshold_rules,
        &eval_ctx,
        &ccy,
        lang,
    );
    let resolved_mode = opts.comparison_mode.clone().unwrap_or_else(|| {
        if let Some(ref m) = matrix {
            if m.rows.len() == 2 && m.cols.len() == 2 {
                "matrix_2x2".to_string()
            } else {
                "matrix".to_string()
            }
        } else if deduped.len() >= 3 {
            "multi_case".to_string()
        } else {
            "pairwise".to_string()
        }
    });

    let member = |id: &str| {
        deduped.iter().find(|r| r.run_id == id).ok_or_else(|| {
            NamiError::Conflict(if lang == "ja" {
                format!("ケース '{id}' はこの比較に含まれていないため、基準または対象にできません。")
            } else {
                format!("Run '{id}' is not part of this comparison, so it cannot be its baseline or target.")
            })
        })
    };
    let explicit_baseline = explicit_baseline_id.map(member).transpose()?;
    let explicit_target = explicit_target_id.map(member).transpose()?;

    // Resolve active bridge pair (baseline -> target) WITHOUT losing any run from `deduped`!
    let (default_base, default_targ) = if resolved_mode == "multi_case" {
        // Ranking question (e.g., A, B, C): compare Runner-up (B) -> Winner (C) so the bridge
        // directly explains what changed between the top two cases!
        if let Some(rk) = &ranking {
            let win = deduped
                .iter()
                .find(|r| r.run_id == rk.winner_run_id)
                .unwrap_or(&deduped[0]);
            let ru = rk
                .runner_up_run_id
                .as_deref()
                .and_then(|id| deduped.iter().find(|r| r.run_id == id))
                .unwrap_or(&deduped[0]);
            (ru.clone(), win.clone())
        } else {
            (deduped[0].clone(), deduped[1].clone())
        }
    } else if resolved_mode == "matrix" || resolved_mode == "matrix_2x2" {
        // Matched matrix: default active pair to primary column's matched portfolio pair (A -> C),
        // or first available matched pair across columns.
        let find_cell = |ri: usize, ci: usize| -> Option<&AnalysisRunRecord> {
            matrix.as_ref().and_then(|m| {
                m.cells
                    .iter()
                    .find(|c| c.row_idx == ri && c.col_idx == ci)
                    .and_then(|c| c.run_id.as_deref())
                    .and_then(|id| deduped.iter().find(|r| r.run_id == id))
            })
        };
        let n_cols = matrix.as_ref().map(|m| m.cols.len()).unwrap_or(2);
        let mut matched_pair = None;
        for ci in 0..n_cols {
            if let (Some(a), Some(c)) = (find_cell(0, ci), find_cell(1, ci)) {
                matched_pair = Some((a.clone(), c.clone()));
                break;
            }
        }
        if let Some(pair) = matched_pair {
            pair
        } else if let (Some(a), Some(b)) = (find_cell(0, 0), find_cell(0, 1)) {
            (a.clone(), b.clone())
        } else {
            (deduped[0].clone(), deduped[1].clone())
        }
    } else {
        (deduped[0].clone(), deduped[1].clone())
    };
    // With only one side named, pair it with a case that differs by the portfolio alone, then by the
    // market alone, then with whichever default case it is not.
    let partner = |named: &AnalysisRunRecord| {
        let differs_once = |portfolio: bool| {
            matrix.as_ref().and_then(|m| {
                let at = m
                    .cells
                    .iter()
                    .find(|c| c.run_id.as_deref() == Some(named.run_id.as_str()))?;
                m.cells
                    .iter()
                    .filter(|c| {
                        (c.row_idx != at.row_idx) == portfolio
                            && (c.col_idx != at.col_idx) != portfolio
                    })
                    .find_map(|c| c.run_id.as_deref())
                    .and_then(|id| deduped.iter().find(|r| r.run_id == id))
            })
        };
        (resolved_mode != "multi_case")
            .then(|| differs_once(true).or_else(|| differs_once(false)))
            .flatten()
            .cloned()
            .unwrap_or_else(|| {
                if default_targ.run_id != named.run_id {
                    default_targ.clone()
                } else {
                    default_base.clone()
                }
            })
    };
    let (pair_base, pair_targ) = match (explicit_baseline, explicit_target) {
        (Some(b), Some(t)) => (b.clone(), t.clone()),
        (Some(b), None) => (b.clone(), partner(b)),
        (None, Some(t)) => (partner(t), t.clone()),
        (None, None) => (default_base, default_targ),
    };

    let mut set_opts = opts.clone();
    set_opts.comparison_mode = Some(resolved_mode.clone());
    set_opts.sort_metric = Some(sort_metric);
    compute_ordered_comparison_inner(&pair_base, &pair_targ, &deduped, &set_opts, ranking, matrix)
}

/// Core ordered comparison engine (`baseline` A -> `target` B) shared by HTTP, MCP, Web UI,
/// MCP Apps widget, accessible tables, and exports.
pub fn compute_ordered_comparison(
    baseline_in: &AnalysisRunRecord,
    target_in: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, NamiError> {
    let mut full_set: Vec<AnalysisRunRecord> = vec![baseline_in.clone(), target_in.clone()];
    for r in extra_runs {
        if r.run_id != baseline_in.run_id && r.run_id != target_in.run_id {
            full_set.push(r.clone());
        }
    }
    let lang = if opts.lang == "ja" { "ja" } else { "en" };
    let ccy = opts
        .display_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| target_in.reporting_currency.clone());
    let sort_metric = opts.sort_metric.as_deref().unwrap_or("smallest_loss");
    let ref_id = opts.reference_run_id.as_deref();
    let ranking = if full_set.len() >= 2 && baseline_in.run_id != target_in.run_id {
        build_ranking_summary_with_ref(&full_set, ref_id, &ccy, sort_metric, lang)
    } else {
        None
    };
    let eval_ctx = ThresholdEvalContext {
        limit_changes: &opts.limit_changes,
        settings_version: opts.settings_version.max(1),
        is_preview: opts.is_preview,
        can_undo: opts.previous_settings_version.is_some()
            && opts.previous_threshold_rules != opts.threshold_rules,
    };
    let matrix = build_matched_matrix_with_context(
        &full_set,
        ref_id,
        &opts.threshold_rules,
        &eval_ctx,
        &ccy,
        lang,
    );
    compute_ordered_comparison_inner(baseline_in, target_in, &full_set, opts, ranking, matrix)
}

fn compute_ordered_comparison_inner(
    baseline_in: &AnalysisRunRecord,
    target_in: &AnalysisRunRecord,
    full_ordered_set: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
    ranking: Option<ComparisonRankingSummary>,
    matrix: Option<ComparisonMatrixView>,
) -> std::result::Result<AnalysisComparisonResponse, NamiError> {
    let (baseline, target) = if opts.swap {
        (target_in, baseline_in)
    } else {
        (baseline_in, target_in)
    };
    let lang = if opts.lang == "ja" { "ja" } else { "en" };
    let ccy = opts
        .display_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| target.reporting_currency.clone());

    let ordered_run_ids: Vec<String> = full_ordered_set.iter().map(|r| r.run_id.clone()).collect();
    let extra_runs: Vec<AnalysisRunRecord> = full_ordered_set
        .iter()
        .filter(|r| r.run_id != baseline.run_id && r.run_id != target.run_id)
        .cloned()
        .collect();
    let dist_labels = build_distinguishable_labels_with_ref(
        full_ordered_set,
        opts.reference_run_id.as_deref(),
        lang,
    );
    let summaries: Vec<AnalysisRunSummary> = full_ordered_set
        .iter()
        .map(|r| {
            let mut s = build_run_summary(r, &ccy);
            if let Some(dl) = dist_labels.get(&r.run_id) {
                if full_ordered_set.len() >= 3 {
                    s.branch_label = dl.clone();
                }
            }
            s
        })
        .collect();

    let comparison_mode = opts.comparison_mode.clone().unwrap_or_else(|| {
        if let Some(ref m) = matrix {
            if m.rows.len() == 2 && m.cols.len() == 2 {
                "matrix_2x2".to_string()
            } else {
                "matrix".to_string()
            }
        } else if full_ordered_set.len() >= 3 {
            "multi_case".to_string()
        } else {
            "pairwise".to_string()
        }
    });
    let missing_case_offers: Vec<MissingCaseOffer> = matrix
        .as_ref()
        .map(|m| {
            m.cells
                .iter()
                .filter_map(|c| c.missing_offer.clone())
                .collect()
        })
        .unwrap_or_default();
    let threshold_evaluation = matrix.as_ref().and_then(|m| m.threshold_evaluation.clone());

    let (pnl_a, rep_a) = run_net_pnl_pct_and_rep(baseline, &ccy);
    let (pnl_b, rep_b) = run_net_pnl_pct_and_rep(target, &ccy);
    let nav_a = run_nav_in_ccy(baseline, &ccy);
    let nav_b = run_nav_in_ccy(target, &ccy);
    let delta_pct_opt = pnl_a.zip(pnl_b).map(|(a, b)| b - a);
    let delta_pct = delta_pct_opt.unwrap_or(0.0);
    let delta_rep = match (rep_a, rep_b) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };

    // Factor shock differences (B - A)
    let mut all_shock_factors: Vec<String> = baseline
        .factor_shocks
        .keys()
        .chain(target.factor_shocks.keys())
        .cloned()
        .collect();
    all_shock_factors.sort();
    all_shock_factors.dedup();
    let mut driver_differences = Vec::new();
    for fk in &all_shock_factors {
        let a = baseline.factor_shocks.get(fk).copied().unwrap_or(0.0);
        let b = target.factor_shocks.get(fk).copied().unwrap_or(0.0);
        if factor_shock_differs(&baseline.factor_shocks, &target.factor_shocks, fk) {
            let display = |shocks: &IndexMap<String, f64>, value: f64| {
                if unset_factor_follows_spy(shocks, fk) {
                    if lang == "ja" {
                        "未設定（SPYに連動）".to_string()
                    } else {
                        "not set (moves with SPY)".to_string()
                    }
                } else {
                    format_factor_val(fk, value)
                }
            };
            let unit = factor_by_name(fk)
                .map(|f| f.unit.as_str())
                .unwrap_or("simple_return");
            driver_differences.push(AssumptionDiffRow {
                key: fk.clone(),
                label: factor_by_name(fk)
                    .map(|f| f.display_name.to_string())
                    .unwrap_or_else(|| fk.clone()),
                unit: unit.to_string(),
                before: Some(a),
                after: Some(b),
                delta: Some(b - a),
                before_display: display(&baseline.factor_shocks, a),
                after_display: display(&target.factor_shocks, b),
                locked: target
                    .locked_factors
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(fk)),
                source: "comparison".to_string(),
            });
        }
    }

    // One missing total leaves nothing to subtract, so no contribution may appear as a change.
    let both_modeled = delta_pct_opt.is_some();
    let attribution = |run: &AnalysisRunRecord, field: &str| {
        if both_modeled {
            run_map_f64(run, field)
        } else {
            IndexMap::new()
        }
    };
    let by_tk_a = attribution(baseline, "by_ticker_total");
    let by_tk_b = attribution(target, "by_ticker_total");
    let by_fac_a = attribution(baseline, "by_factor_naive");
    let by_fac_b = attribution(target, "by_factor_naive");
    let by_shap_a = attribution(baseline, "by_factor_conditional_shapley");
    let by_shap_b = attribution(target, "by_factor_conditional_shapley");

    let comparability = compute_comparability(ComparabilityContext {
        baseline,
        target,
        extra_runs: &extra_runs,
        pnl_a,
        pnl_b,
        nav_a,
        nav_b,
        by_tk_a: &by_tk_a,
        by_tk_b: &by_tk_b,
        by_fac_a: &by_fac_a,
        by_fac_b: &by_fac_b,
        matrix: matrix.as_ref(),
        lang,
    });

    let mut accounts_by_ticker: IndexMap<String, Vec<String>> = IndexMap::new();
    for p in target
        .resolved_positions
        .iter()
        .chain(baseline.resolved_positions.iter())
    {
        if let Some(account) = p
            .account
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            let named = accounts_by_ticker
                .entry(p.ticker.trim().to_ascii_uppercase())
                .or_default();
            if !named.iter().any(|a| a == account) {
                named.push(account.to_string());
            }
        }
    }

    // Build per-holding metadata index (preserving distinct instruments/accounts/proxies)
    let mut pos_meta_b: IndexMap<String, PositionMeta> = IndexMap::new();
    for p in target
        .resolved_positions
        .iter()
        .chain(baseline.resolved_positions.iter())
    {
        let key = p.ticker.trim().to_ascii_uppercase();
        pos_meta_b.entry(key).or_insert_with(|| {
            (
                p.instrument_id.clone(),
                p.risk_proxy.as_ref().map(|rp| format!("{:?}", rp.mode)),
            )
        });
    }

    // Stored betas on target run for per-holding factor-delta drill-down
    let betas_b = target
        .payload
        .get("ticker_betas_rel")
        .and_then(Value::as_object);

    // 1. Holdings Union Breakdown (A, B, B - A)
    let mut holding_keys: Vec<String> = by_tk_a
        .keys()
        .chain(by_tk_b.keys())
        .chain(baseline.holdings_weights.keys())
        .chain(target.holdings_weights.keys())
        .cloned()
        .collect();
    holding_keys.sort();
    holding_keys.dedup();
    if !both_modeled {
        holding_keys.clear();
    }

    let mut holding_rows = Vec::with_capacity(holding_keys.len());
    for tk in holding_keys {
        let wa = baseline.holdings_weights.get(&tk).copied();
        let wb = target.holdings_weights.get(&tk).copied();
        let ca = by_tk_a.get(&tk).copied();
        let cb = by_tk_b.get(&tk).copied();
        let status = match (wa, wb, ca, cb) {
            (Some(_), Some(_), None, _) | (Some(_), Some(_), _, None) => "missing_data",
            (None, Some(_), _, _) => "added",
            (Some(_), None, _, _) => "exited",
            _ => "common",
        };
        let a_pct = ca.unwrap_or(0.0);
        let b_pct = cb.unwrap_or(0.0);
        let d_pct = b_pct - a_pct;
        let a_rep = nav_a.map(|n| a_pct * n);
        let b_rep = nav_b.map(|n| b_pct * n);
        let d_rep = match (a_rep, b_rep) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };

        // Compute per-factor delta terms for this holding when betas & shock diffs are available
        let mut f_terms = Vec::new();
        if comparability.same_holdings {
            if let (Some(w_eff), Some(tk_betas)) = (
                wb.or(wa),
                betas_b.and_then(|m| m.get(&tk)).and_then(Value::as_object),
            ) {
                for dd in &driver_differences {
                    if let Some(beta) = tk_betas.get(&dd.key).and_then(Value::as_f64) {
                        let d_shock = dd.delta.unwrap_or(0.0);
                        let term_pct = w_eff * beta * d_shock;
                        if term_pct.abs() > 1e-9 {
                            f_terms.push(ComparisonFactorTerm {
                                factor: dd.key.clone(),
                                label: dd.label.clone(),
                                delta_pct: term_pct,
                                delta_reporting: nav_b.map(|n| term_pct * n),
                                shock_before_display: Some(dd.before_display.clone()),
                                shock_after_display: Some(dd.after_display.clone()),
                            });
                        }
                    }
                }
                f_terms.sort_by(|x, y| y.delta_pct.abs().total_cmp(&x.delta_pct.abs()));
            }
        }

        let (instrument_id, risk_proxy) = pos_meta_b
            .get(&tk.to_ascii_uppercase())
            .cloned()
            .unwrap_or((None, None));
        let account = accounts_by_ticker
            .get(&tk.to_ascii_uppercase())
            .map(|accounts| accounts.join(", "));

        holding_rows.push(ComparisonBridgeRow {
            id: tk.clone(),
            key: tk.clone(),
            label: tk.clone(),
            group_kind: "holding".to_string(),
            baseline_pct: a_pct,
            target_pct: b_pct,
            delta_pct: d_pct,
            baseline_reporting: a_rep,
            target_reporting: b_rep,
            delta_reporting: d_rep,
            baseline_weight: wa,
            target_weight: wb,
            status: status.to_string(),
            contrarian: false,
            account,
            instrument_id,
            risk_proxy,
            factor_terms: f_terms,
            children_count: None,
            children: Vec::new(),
        });
    }

    let holdings_breakdown = finalize_breakdown_view(
        "holdings",
        if lang == "ja" {
            "銘柄別の寄与変化 (B − A)".to_string()
        } else {
            "Holding Contribution Changes (B − A)".to_string()
        },
        if lang == "ja" {
            "各銘柄のシナリオ損益寄与（by_ticker_total）の差分 B − A。構造リスク寄与（ボラティリティ寄与）とは別指標です。".to_string()
        } else {
            "Exact delta of recorded holding scenario contributions (by_ticker_total_B − by_ticker_total_A). Separate from structural volatility share and not additive with factor totals.".to_string()
        },
        if lang == "ja" {
            "プラス (+) = 損失縮小または利益拡大（改善）、マイナス (−) = 損失拡大または利益縮小（悪化）。".to_string()
        } else {
            "Positive (+) = smaller loss / better outcome; Negative (−) = deeper loss / worse outcome.".to_string()
        },
        &opts.ranking_mode,
        opts.top_n,
        opts.expand_other,
        holding_rows,
        delta_pct,
        delta_rep,
        &ccy,
        lang,
    );

    // 2. Direct Factor Breakdown (delta of by_factor_naive)
    let mut fac_keys: Vec<String> = by_fac_a.keys().chain(by_fac_b.keys()).cloned().collect();
    fac_keys.sort();
    fac_keys.dedup();
    let mut fac_rows = Vec::new();
    for fk in fac_keys {
        let a_pct = by_fac_a.get(&fk).copied().unwrap_or(0.0);
        let b_pct = by_fac_b.get(&fk).copied().unwrap_or(0.0);
        let d_pct = b_pct - a_pct;
        if d_pct.abs() <= 1e-10 && baseline.run_id != target.run_id {
            continue;
        }
        let a_rep = nav_a.map(|n| a_pct * n);
        let b_rep = nav_b.map(|n| b_pct * n);
        let d_rep = match (a_rep, b_rep) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };
        let label = factor_by_name(&fk)
            .map(|f| format!("{} ({})", f.short_label, fk))
            .unwrap_or_else(|| fk.clone());
        fac_rows.push(ComparisonBridgeRow {
            id: format!("factor:{fk}"),
            key: fk,
            label,
            group_kind: "factor_direct".to_string(),
            baseline_pct: a_pct,
            target_pct: b_pct,
            delta_pct: d_pct,
            baseline_reporting: a_rep,
            target_reporting: b_rep,
            delta_reporting: d_rep,
            baseline_weight: None,
            target_weight: None,
            status: "common".to_string(),
            contrarian: false,
            account: None,
            instrument_id: None,
            risk_proxy: None,
            factor_terms: Vec::new(),
            children_count: None,
            children: Vec::new(),
        });
    }

    let factors_direct_breakdown = finalize_breakdown_view(
        "factors_direct",
        if lang == "ja" {
            "直接ファクター寄与の変化（by_factor_naive 差分）".to_string()
        } else {
            "Direct Factor Contribution Changes (by_factor_naive delta)".to_string()
        },
        if lang == "ja" {
            "直接モデル化されたファクターショック寄与（by_factor_naive）の差分。銘柄別の合計とは同じ総変化を別視点で分解したものであり、両者を合算してはいけません。".to_string()
        } else {
            "Direct modeled factor shock attribution delta (by_factor_naive_B − by_factor_naive_A). Independent decomposition of the same total delta; never add holding and factor totals together.".to_string()
        },
        if lang == "ja" {
            "プラス (+) = 当該ファクター変更による損失縮小（改善）、マイナス (−) = 損失拡大（悪化）。".to_string()
        } else {
            "Positive (+) = factor shock change narrowed portfolio loss; Negative (−) = factor shock change deepened loss.".to_string()
        },
        &opts.ranking_mode,
        None,
        true,
        fac_rows,
        delta_pct,
        delta_rep,
        &ccy,
        lang,
    );

    // 3. Separate Conditional Shapley Breakdown (when available on both runs)
    let factors_shapley_breakdown = if !by_shap_a.is_empty() && !by_shap_b.is_empty() {
        let mut s_keys: Vec<String> = by_shap_a.keys().chain(by_shap_b.keys()).cloned().collect();
        s_keys.sort();
        s_keys.dedup();
        let mut s_rows = Vec::new();
        for fk in s_keys {
            let a_pct = by_shap_a.get(&fk).copied().unwrap_or(0.0);
            let b_pct = by_shap_b.get(&fk).copied().unwrap_or(0.0);
            let d_pct = b_pct - a_pct;
            if d_pct.abs() <= 1e-10 && baseline.run_id != target.run_id {
                continue;
            }
            let a_rep = nav_a.map(|n| a_pct * n);
            let b_rep = nav_b.map(|n| b_pct * n);
            let d_rep = match (a_rep, b_rep) {
                (Some(a), Some(b)) => Some(b - a),
                _ => None,
            };
            let label = factor_by_name(&fk)
                .map(|f| format!("{} ({})", f.short_label, fk))
                .unwrap_or_else(|| fk.clone());
            s_rows.push(ComparisonBridgeRow {
                id: format!("shapley:{fk}"),
                key: fk,
                label,
                group_kind: "factor_shapley".to_string(),
                baseline_pct: a_pct,
                target_pct: b_pct,
                delta_pct: d_pct,
                baseline_reporting: a_rep,
                target_reporting: b_rep,
                delta_reporting: d_rep,
                baseline_weight: None,
                target_weight: None,
                status: "common".to_string(),
                contrarian: false,
                account: None,
                instrument_id: None,
                risk_proxy: None,
                factor_terms: Vec::new(),
                children_count: None,
                children: Vec::new(),
            });
        }
        Some(finalize_breakdown_view(
            "factors_shapley",
            if lang == "ja" {
                "条件付きシャプレー要因の変化（相関配分ベース）".to_string()
            } else {
                "Conditional Shapley Factor Changes (Correlation-Aware)".to_string()
            },
            if lang == "ja" {
                "共分散行列に基づく条件付きシャプレー値の差分。相関の高いファクター間では共変配分により直接ファクター差分（by_factor_naive）と符号が異なる場合があります。".to_string()
            } else {
                "Delta of Ledoit–Wolf Conditional Shapley values. Correlated factors can receive different signs than direct naive attribution because shared covariance is allocated across correlated shocks.".to_string()
            },
            if lang == "ja" {
                "直接ファクター寄与とは別定義の分解です。合算せず単独で参照してください。"
                    .to_string()
            } else {
                "Separate correlation-aware decomposition; reconcile on its own scale and do not add to direct factor or holding totals.".to_string()
            },
            &opts.ranking_mode,
            None,
            true,
            s_rows,
            delta_pct,
            delta_rep,
            &ccy,
            lang,
        ))
    } else {
        None
    };

    let comparison_id = opts.existing_comparison_id.clone().unwrap_or_else(|| {
        let mut id_seed = format!("{}:{}", baseline.run_id, target.run_id);
        if ordered_run_ids.len() > 2 {
            id_seed.push(':');
            id_seed.push_str(&ordered_run_ids.join(","));
        }
        make_opaque_id("ancmp", &id_seed)
    });

    // Compute deterministic feasible position sizing whenever explicitly requested OR
    // whenever a matched matrix has active user-defined threshold rules ($0, pure pinned arithmetic).
    let has_confirmed_sizing_children = full_ordered_set
        .iter()
        .any(|r| r.sizing_provenance().is_some());
    let run_sizing = |req: &PositionSizingRequest| {
        let compute = || {
            compute_feasible_position_size(
                full_ordered_set,
                matrix.as_ref().expect("checked matrix"),
                &opts.threshold_rules,
                req,
                Some(&comparison_id),
                &ccy,
                lang,
            )
        };
        compute()
    };
    let mut position_sizing = if matrix.is_some() {
        if let Some(ref sreq) = opts.sizing_request {
            Some(Box::new(run_sizing(sreq)))
        } else if !opts.threshold_rules.is_empty() && !has_confirmed_sizing_children {
            let default_req = PositionSizingRequest::default();
            let res = run_sizing(&default_req);
            if res.preconditions.passed {
                Some(Box::new(res))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    if let Some(ref mut ps) = position_sizing {
        if let Some(ref mut offer) = ps.multi_market_test_offer {
            offer.settings_version = Some(opts.settings_version.max(1));
        }
    }

    let active_factors_view = if opts.factor_method == "shapley" {
        factors_shapley_breakdown
            .as_ref()
            .unwrap_or(&factors_direct_breakdown)
    } else {
        &factors_direct_breakdown
    };

    let mut holdings_chart = build_change_waterfall_chart(
        baseline,
        target,
        &extra_runs,
        &comparison_id,
        &holdings_breakdown,
        &comparability,
        pnl_a.unwrap_or(0.0),
        pnl_b.unwrap_or(0.0),
        nav_a,
        nav_b,
        factors_shapley_breakdown.is_some(),
        "holding",
        None,
        opts.expand_other,
        opts.selected_mark_id.as_deref(),
        &ccy,
        lang,
    );
    let mut factors_chart = build_change_waterfall_chart(
        baseline,
        target,
        &extra_runs,
        &comparison_id,
        active_factors_view,
        &comparability,
        pnl_a.unwrap_or(0.0),
        pnl_b.unwrap_or(0.0),
        nav_a,
        nav_b,
        factors_shapley_breakdown.is_some(),
        "factor",
        Some(
            if opts.factor_method == "shapley" && factors_shapley_breakdown.is_some() {
                "shapley"
            } else {
                "direct"
            },
        ),
        true,
        opts.selected_mark_id.as_deref(),
        &ccy,
        lang,
    );

    let runs_query = if ordered_run_ids.len() > 2 {
        format!("&runs={}", ordered_run_ids.join(","))
    } else {
        String::new()
    };
    let mode_query = if comparison_mode != "pairwise" {
        format!("&cmp_mode={comparison_mode}")
    } else {
        String::new()
    };
    let metric_query = opts
        .sort_metric
        .as_deref()
        .filter(|m| *m != "smallest_loss")
        .map(|m| format!("&cmp_metric={m}"))
        .unwrap_or_default();
    let preview_query = if opts.is_preview {
        let encoded_rules: Vec<String> = opts
            .threshold_rules
            .iter()
            .filter(|r| r.enabled)
            .map(|r| {
                format!(
                    "{}:{}:{}:{}",
                    r.kind,
                    r.market_role.as_deref().unwrap_or("all"),
                    r.threshold_value,
                    r.currency.as_deref().unwrap_or(&ccy)
                )
            })
            .collect();
        if encoded_rules.is_empty() {
            "&preview=1".to_string()
        } else {
            format!("&preview=1&limits={}", encoded_rules.join(","))
        }
    } else {
        String::new()
    };
    let mut sizing_query = String::new();
    if let Some(ref s) = opts.sizing_request {
        if let Some(v) = s.preview_size {
            sizing_query.push_str(&format!("&size_preview={v:.4}"));
        }
        if !s.size_unit.is_empty() && s.size_unit != "pct_of_holding" {
            sizing_query.push_str(&format!("&size_unit={}", s.size_unit));
        }
        if let Some(ref pid) = s.preview_id {
            sizing_query.push_str(&format!("&preview_id={pid}"));
        }
    }
    for ch in [&mut holdings_chart, &mut factors_chart] {
        ch.compared_run_ids = ordered_run_ids.clone();
        if !runs_query.is_empty() {
            ch.deep_link_path.push_str(&runs_query);
        }
        if !mode_query.is_empty() {
            ch.deep_link_path.push_str(&mode_query);
        }
        if !metric_query.is_empty() {
            ch.deep_link_path.push_str(&metric_query);
        }
        if !preview_query.is_empty() {
            ch.deep_link_path.push_str(&preview_query);
        }
        if !sizing_query.is_empty() {
            ch.deep_link_path.push_str(&sizing_query);
        }
        if let Some(br) = ch.comparison_bridge.as_mut() {
            if full_ordered_set.len() >= 3 {
                if let Some(bl) = dist_labels.get(&baseline.run_id) {
                    br.baseline_label = bl.clone();
                }
                if let Some(tl) = dist_labels.get(&target.run_id) {
                    br.target_label = tl.clone();
                }
            }
            br.comparison_mode = Some(comparison_mode.clone());
            br.ordered_run_ids = ordered_run_ids.clone();
            br.reference_run_id = opts.reference_run_id.clone();
            br.matrix = matrix.clone().map(Box::new);
            br.ranking = ranking.clone().map(Box::new);
            br.threshold_evaluation = threshold_evaluation.clone();
            br.position_sizing = position_sizing.clone();
            br.missing_case_offers = missing_case_offers.clone();
        }
        if let Some(ser) = ch.series.first_mut() {
            ser.points = full_ordered_set
                .iter()
                .enumerate()
                .filter_map(|(idx, r)| {
                    let p = run_total_pnl(r)?;
                    let nr = run_nav_in_ccy(r, &ccy).map(|n| p * n);
                    let lbl = if full_ordered_set.len() >= 3 {
                        dist_labels
                            .get(&r.run_id)
                            .cloned()
                            .unwrap_or_else(|| r.branch_label.clone())
                    } else {
                        r.branch_label.clone()
                    };
                    Some(ChartDataPoint {
                        id: r.run_id.clone(),
                        label: lbl,
                        value: p,
                        secondary_value: nr,
                        pct_value: Some(p),
                        category: Some(if idx == 0 {
                            "baseline".to_string()
                        } else {
                            "branch".to_string()
                        }),
                        color_role: if p < 0.0 {
                            "loss".to_string()
                        } else {
                            "gain".to_string()
                        },
                        detail: Some(format!(
                            "{:+.2}%{}",
                            p * 100.0,
                            nr.map(|v| format!(" · {}", format_signed_money(v, &ccy)))
                                .unwrap_or_default()
                        )),
                        infeasible: false,
                        is_reference: idx == 0,
                    })
                })
                .collect();
        }
        if !both_modeled {
            ch.waterfall_bars.clear();
            ch.table_rows.clear();
            ch.data_requirement = Some(missing_pnl_note(baseline, target, lang));
        }
    }

    let primary_chart = if opts.group_by == "factor" {
        factors_chart.clone()
    } else {
        holdings_chart.clone()
    };

    let multi_prefix = if comparison_mode == "matrix"
        || comparison_mode == "matrix_2x2"
        || comparison_mode == "multi_case"
        || opts.asks_why_interaction
        || threshold_evaluation.is_some()
    {
        build_multi_case_headline_markdown(
            matrix.as_ref(),
            ranking.as_ref(),
            &comparison_mode,
            opts.asks_why_interaction,
            &ccy,
            lang,
        )
    } else {
        String::new()
    };
    let pair_md = build_comparison_summary_markdown(
        baseline,
        target,
        &summaries,
        &driver_differences,
        &comparability,
        &holdings_breakdown,
        &factors_direct_breakdown,
        factors_shapley_breakdown.as_ref(),
        pnl_a,
        pnl_b,
        rep_a,
        rep_b,
        &ccy,
        lang,
    );
    let sizing_prefix = if opts.sizing_request.is_some() {
        position_sizing
            .as_ref()
            .map(|ps| format!("{}\n", ps.summary_markdown))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let md = format!("{sizing_prefix}{multi_prefix}{pair_md}");

    // Build strictly currency-consistent TraceableFacts
    let mut facts = Vec::new();
    let delta_pp = delta_pct * 100.0;
    let headline_rows: Vec<TraceableCalculationRow> = holdings_breakdown
        .rows
        .iter()
        .map(|r| TraceableCalculationRow {
            item: r.label.clone(),
            value: r.delta_reporting.unwrap_or(r.delta_pct),
            display: format!(
                "{} ({:+.6} pp)",
                r.delta_reporting
                    .map(|v| format_signed_money(v, &ccy))
                    .unwrap_or_else(|| "—".to_string()),
                r.delta_pct * 100.0
            ),
            detail: format!(
                "A: {} -> B: {}{}",
                r.baseline_reporting
                    .map(|v| format_signed_money(v, &ccy))
                    .unwrap_or_else(|| format!("{:+.4}%", r.baseline_pct * 100.0)),
                r.target_reporting
                    .map(|v| format_signed_money(v, &ccy))
                    .unwrap_or_else(|| format!("{:+.4}%", r.target_pct * 100.0)),
                if r.contrarian {
                    " [opposite to net change]"
                } else {
                    ""
                }
            ),
        })
        .collect();
    if both_modeled {
        facts.push(TraceableFact {
            label: if lang == "ja" {
                format!("変化要因分解（銘柄別 B − A · {ccy}）")
            } else {
                format!("Change Attribution by Holding (B − A · {ccy})")
            },
            value_display: format!(
                "{} ({delta_pp:+.6} pp)",
                delta_rep
                    .map(|v| format_signed_money(v, &ccy))
                    .unwrap_or_else(|| format!("{delta_pp:+.6} pp"))
            ),
            run_id: target.run_id.clone(),
            metric: "comparison_holding_delta".to_string(),
            formula: "Delta_i = by_ticker_total_B(i) * NAV_B - by_ticker_total_A(i) * NAV_A; Sum(Delta_i) + Residual = Total_B - Total_A".to_string(),
            denominator: nav_b.map(|n| format!("Pinned NAV {}", format_money(n, &ccy))),
            sign_convention: holdings_breakdown.sign_explanation.clone(),
            currency: ccy.clone(),
            horizon: target.horizon_label.clone(),
            exclusions: comparability.differences.clone(),
            rows: headline_rows,
        });
    }

    if !factors_direct_breakdown.rows.is_empty() {
        let fac_calc_rows: Vec<TraceableCalculationRow> = factors_direct_breakdown
            .rows
            .iter()
            .map(|r| TraceableCalculationRow {
                item: r.label.clone(),
                value: r.delta_reporting.unwrap_or(r.delta_pct),
                display: format!(
                    "{} ({:+.6} pp)",
                    r.delta_reporting
                        .map(|v| format_signed_money(v, &ccy))
                        .unwrap_or_else(|| "—".to_string()),
                    r.delta_pct * 100.0
                ),
                detail: format!(
                    "A: {} -> B: {}",
                    r.baseline_reporting
                        .map(|v| format_signed_money(v, &ccy))
                        .unwrap_or_else(|| format!("{:+.4}%", r.baseline_pct * 100.0)),
                    r.target_reporting
                        .map(|v| format_signed_money(v, &ccy))
                        .unwrap_or_else(|| format!("{:+.4}%", r.target_pct * 100.0)),
                ),
            })
            .collect();
        facts.push(TraceableFact {
            label: if lang == "ja" {
                format!("直接ファクター寄与の変化（by_factor_naive · {ccy}）")
            } else {
                format!("Direct Factor Attribution Delta (by_factor_naive · {ccy})")
            },
            value_display: format!(
                "{} ({:+.6} pp)",
                factors_direct_breakdown
                    .sum_delta_reporting
                    .map(|v| format_signed_money(v, &ccy))
                    .unwrap_or_else(|| format!("{:+.6} pp", factors_direct_breakdown.sum_delta_pct * 100.0)),
                factors_direct_breakdown.sum_delta_pct * 100.0
            ),
            run_id: target.run_id.clone(),
            metric: "comparison_factor_direct_delta".to_string(),
            formula: "FactorDelta_f = by_factor_naive_B(f) * NAV_B - by_factor_naive_A(f) * NAV_A (independent view; do not add to holdings total)".to_string(),
            denominator: nav_b.map(|n| format!("Pinned NAV {}", format_money(n, &ccy))),
            sign_convention: factors_direct_breakdown.sign_explanation.clone(),
            currency: ccy.clone(),
            horizon: target.horizon_label.clone(),
            exclusions: Vec::new(),
            rows: fac_calc_rows,
        });
    }

    if let Some(ref te) = threshold_evaluation {
        let chk_rows: Vec<TraceableCalculationRow> = te
            .checks
            .iter()
            .map(|c| TraceableCalculationRow {
                item: format!("{} ({})", c.market_label, c.label),
                value: c.observed_value.unwrap_or(0.0),
                display: format!(
                    "{} vs {} ({})",
                    c.observed_display, c.threshold_display, c.margin_display
                ),
                detail: c
                    .formula
                    .clone()
                    .or_else(|| c.missing_reason.clone())
                    .unwrap_or_else(|| c.status.clone()),
            })
            .collect();
        facts.insert(
            0,
            TraceableFact {
                label: if lang == "ja" {
                    format!("ユーザー条件チェック（{} · {ccy}）", te.overall_status)
                } else {
                    format!("User Limit Evaluation ({} · {ccy})", te.overall_status)
                },
                value_display: te.headline.clone(),
                run_id: target.run_id.clone(),
                metric: "comparison_threshold_check".to_string(),
                formula: "Matched market delta = Alternate P&L - Full P&L; Upside cost = max(0, -(Alternate - Full)); evaluated at full precision in pinned FX".to_string(),
                denominator: nav_b.map(|n| format!("Pinned NAV {}", format_money(n, &ccy))),
                sign_convention: "Positive margin = within limit (pass); Negative margin = shortfall/excess (fail)".to_string(),
                currency: ccy.clone(),
                horizon: target.horizon_label.clone(),
                exclusions: te
                    .missing_cases
                    .iter()
                    .map(|m| format!("Missing case: {}", m.label))
                    .collect(),
                rows: chk_rows,
            },
        );
    }

    let now = Utc::now();
    let fx_basis_note = target
        .fx_snapshot
        .as_ref()
        .or(baseline.fx_snapshot.as_ref())
        .map(|f| {
            format!(
                "{} ({})",
                f.effective_date
                    .as_deref()
                    .or(f.requested_date.as_deref())
                    .unwrap_or("dated"),
                f.snapshot_id
            )
        });
    let persisted_view = PersistedComparisonView {
        comparison_id: comparison_id.clone(),
        analysis_id: target.analysis_id.clone(),
        baseline_run_id: baseline.run_id.clone(),
        target_run_id: target.run_id.clone(),
        run_ids: ordered_run_ids.clone(),
        reference_run_id: opts.reference_run_id.clone(),
        threshold_rules: opts.threshold_rules.clone(),
        baseline_hash: baseline.input_pin_hash.clone(),
        target_hash: target.input_pin_hash.clone(),
        reporting_currency: ccy.clone(),
        active_tab: if opts.group_by == "factor" {
            "factors".to_string()
        } else {
            "holdings".to_string()
        },
        factor_method: Some(opts.factor_method.clone()),
        comparison_mode: Some(comparison_mode.clone()),
        sort_metric: opts.sort_metric.clone(),
        fx_basis_note,
        language: Some(lang.to_string()),
        top_n: opts.top_n,
        ranking_mode: Some(opts.ranking_mode.clone()),
        expand_other: opts.expand_other,
        selected_mark_id: opts.selected_mark_id.clone(),
        chart_version: 1,
        settings_version: opts.settings_version.max(1),
        previous_threshold_rules: opts.previous_threshold_rules.clone(),
        previous_settings_version: opts.previous_settings_version,
        is_preview: opts.is_preview,
        source_comparison_id: opts.source_comparison_id.clone(),
        preview_sizing_value: opts.sizing_request.as_ref().and_then(|s| s.preview_size),
        preview_sizing_unit: opts.sizing_request.as_ref().map(|s| s.size_unit.clone()),
        active_preview_id: position_sizing
            .as_deref()
            .and_then(|p| p.preview_id.clone()),
        active_preview_digest: position_sizing
            .as_deref()
            .and_then(|p| p.preview_digest.clone()),
        active_sizing_request: opts.sizing_request.clone(),
        persisted_previews: Vec::new(),
        verification_report: None,
        created_at: now,
        updated_at: now,
    };

    // Collect warnings and explicit coverage checks across EVERY member (including slot 0 & extra_runs!)
    let mut warnings = Vec::new();
    let mut coverage_warnings = Vec::new();
    for r in full_ordered_set {
        for w in &r.warnings {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
        let has_cov_gap = r.data_complete == Some(false)
            || r.excluded_balance_count > 0
            || r.coverage.as_ref().is_some_and(|c| {
                c.unknown_value_count > 0 || c.stale_price_count > 0 || c.unmodeled_weight > 1e-6
            });
        if has_cov_gap {
            let cw = if lang == "ja" {
                format!(
                    "ケース `{}` に未カバー・除外残高または未評価資産が含まれています。",
                    r.run_id
                )
            } else {
                format!(
                    "Case `{}` has partial coverage, excluded balances, or unpriced/unmodeled exposure.",
                    r.run_id
                )
            };
            if !coverage_warnings.contains(&cw) {
                coverage_warnings.push(cw.clone());
            }
            if !warnings.contains(&cw) {
                warnings.push(cw);
            }
        }
        if run_total_pnl(r).is_none() {
            let mw = if lang == "ja" {
                format!(
                    "ケース `{}` は損益データが欠落しているため 0 補完せず未算出として扱います。",
                    r.run_id
                )
            } else {
                format!(
                    "Case `{}` is missing modeled P&L; withholding attribution rather than substituting zero.",
                    r.run_id
                )
            };
            if !coverage_warnings.contains(&mw) {
                coverage_warnings.push(mw.clone());
            }
            if !warnings.contains(&mw) {
                warnings.push(mw);
            }
        }
    }
    for d in &comparability.differences {
        if !warnings.contains(d) {
            warnings.push(d.clone());
        }
    }
    if let Some(m) = &matrix {
        for w in m
            .comparability_warnings
            .iter()
            .chain(m.confounding_warnings.iter())
        {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }
    if !opts.stale_or_missing_run_ids.is_empty() {
        warnings.push(if lang == "ja" {
            format!(
                "比較セット内の一部ケースが見つかりません（期限切れまたは削除済み: {}）。代替ケースへの自動置換は行っていません。",
                opts.stale_or_missing_run_ids.join(", ")
            )
        } else {
            format!(
                "Some runs in this saved comparison are missing or expired ({}); no substitute run was silently added.",
                opts.stale_or_missing_run_ids.join(", ")
            )
        });
    }

    let deep_link_path = primary_chart.deep_link_path.clone();

    Ok(AnalysisComparisonResponse {
        analysis_id: target.analysis_id.clone(),
        comparison_id: Some(comparison_id),
        comparison_mode,
        ordered_run_ids,
        reference_run_id: opts.reference_run_id.clone(),
        baseline_run_id: Some(baseline.run_id.clone()),
        target_run_id: Some(target.run_id.clone()),
        baseline_hash: Some(baseline.input_pin_hash.clone()),
        target_hash: Some(target.input_pin_hash.clone()),
        reporting_currency: ccy,
        fx_snapshot: target
            .fx_snapshot
            .clone()
            .or_else(|| baseline.fx_snapshot.clone()),
        comparability: Some(comparability),
        baseline_pnl_pct: pnl_a,
        target_pnl_pct: pnl_b,
        headline_delta_pct: delta_pct_opt,
        baseline_pnl_reporting: rep_a,
        target_pnl_reporting: rep_b,
        headline_delta_reporting: delta_rep,
        runs: summaries,
        ranking: ranking.map(Box::new),
        matrix: matrix.map(Box::new),
        threshold_evaluation,
        position_sizing,
        coverage_warnings,
        missing_case_offers,
        stale_or_missing_run_ids: opts.stale_or_missing_run_ids.clone(),
        driver_differences,
        holdings_breakdown: Some(holdings_breakdown),
        factors_direct_breakdown: Some(factors_direct_breakdown),
        factors_shapley_breakdown,
        chart: primary_chart,
        holdings_chart: Some(holdings_chart),
        factors_chart: Some(factors_chart),
        summary_markdown: md,
        facts,
        deep_link_path: Some(deep_link_path),
        persisted_view: Some(persisted_view),
        verification_report: None,
        warnings,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_comparison_summary_markdown(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    summaries: &[AnalysisRunSummary],
    driver_differences: &[AssumptionDiffRow],
    comparability: &ComparisonComparability,
    holdings: &ComparisonBreakdownView,
    factors_direct: &ComparisonBreakdownView,
    factors_shapley: Option<&ComparisonBreakdownView>,
    pnl_a: Option<f64>,
    pnl_b: Option<f64>,
    rep_a: Option<f64>,
    rep_b: Option<f64>,
    ccy: &str,
    lang: &str,
) -> String {
    let (Some(pnl_a), Some(pnl_b)) = (pnl_a, pnl_b) else {
        let mut md = format!("**{}**\n", missing_pnl_note(baseline, target, lang));
        push_case_list(&mut md, summaries, ccy, lang);
        return md;
    };
    let delta_pct = pnl_b - pnl_a;
    let delta_pp = delta_pct * 100.0;
    let delta_rep = match (rep_a, rep_b) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };

    // Identify ONLY material helpers (+delta) and adverse offsets (-delta) so below-precision
    // re-estimation drift (e.g. 0.00 displayed change on NVDA/VTI) NEVER pollutes the narrative!
    let mut helpers: Vec<&ComparisonBridgeRow> = holdings
        .all_rows
        .iter()
        .filter(|r| r.delta_pct > 0.0 && is_material_delta(r.delta_pct, r.delta_reporting, ccy))
        .collect();
    helpers.sort_by(|a, b| b.delta_pct.total_cmp(&a.delta_pct));
    let mut hurts: Vec<&ComparisonBridgeRow> = holdings
        .all_rows
        .iter()
        .filter(|r| r.delta_pct < 0.0 && is_material_delta(r.delta_pct, r.delta_reporting, ccy))
        .collect();
    hurts.sort_by(|a, b| a.delta_pct.total_cmp(&b.delta_pct));

    let fmt_list = |items: &[&ComparisonBridgeRow]| -> String {
        let names: Vec<String> = items.iter().take(4).map(|r| r.label.clone()).collect();
        match names.len() {
            0 => String::new(),
            1 => names[0].clone(),
            2 => {
                if lang == "ja" {
                    format!("{}・{}", names[0], names[1])
                } else {
                    format!("{} and {}", names[0], names[1])
                }
            }
            _ => {
                if lang == "ja" {
                    names.join("・")
                } else {
                    let last = names.last().unwrap().clone();
                    format!("{} and {last}", names[..names.len() - 1].join(", "))
                }
            }
        }
    };

    let helped_names = fmt_list(&helpers);
    let hurt_names = fmt_list(&hurts);
    // "Smaller/deeper losses" is only true of holdings that lose money in both cases.
    let losing_in_both = |items: &[&ComparisonBridgeRow]| {
        items
            .iter()
            .take(4)
            .all(|r| r.baseline_pct <= 0.0 && r.target_pct <= 0.0)
    };
    let (helped_en, helped_ja) = if losing_in_both(&helpers) {
        ("smaller losses on", "損失縮小")
    } else {
        ("better results on", "損益改善")
    };
    let (hurt_en, hurt_ja) = if losing_in_both(&hurts) {
        ("deeper losses on", "損失拡大")
    } else {
        ("weaker results on", "損益悪化")
    };
    let improved = delta_pct > 0.0;
    let movers = match (lang == "ja", improved) {
        _ if (improved && helped_names.is_empty()) || (!improved && hurt_names.is_empty()) => {
            String::new()
        }
        (true, true) if hurt_names.is_empty() => {
            format!(" {helped_names} の{helped_ja}が改善を牽引しました。")
        }
        (true, true) => {
            format!(" {helped_names} の{helped_ja}が {hurt_names} の{hurt_ja}を上回りました。")
        }
        (true, false) if helped_names.is_empty() => {
            format!(" {hurt_names} の{hurt_ja}が主な要因です。")
        }
        (true, false) => {
            format!(" {hurt_names} の{hurt_ja}が {helped_names} の{helped_ja}を上回りました。")
        }
        (false, true) if hurt_names.is_empty() => format!(
            " {} {helped_names} drove the improvement.",
            capitalize(helped_en)
        ),
        (false, true) => format!(
            " {} {helped_names} more than offset {hurt_en} {hurt_names}.",
            capitalize(helped_en)
        ),
        (false, false) if helped_names.is_empty() => {
            format!(" {} {hurt_names} drove the move.", capitalize(hurt_en))
        }
        (false, false) => format!(
            " {} {hurt_names} outweighed {helped_en} {helped_names}.",
            capitalize(hurt_en)
        ),
    };
    let max_offset = holdings
        .all_rows
        .iter()
        .map(|r| r.delta_pct.abs())
        .fold(0.0_f64, f64::max);

    let mut md = String::new();
    let abs_a_str = rep_a
        .map(|v| format_money(v.abs(), ccy))
        .unwrap_or_else(|| format!("{:.2}%", pnl_a.abs() * 100.0));
    let abs_b_str = rep_b
        .map(|v| format_money(v.abs(), ccy))
        .unwrap_or_else(|| format!("{:.2}%", pnl_b.abs() * 100.0));
    let abs_d_str = delta_rep
        .map(|v| format_money(v.abs(), ccy))
        .unwrap_or_else(|| format!("{:.6} pp", delta_pp.abs()));

    if baseline.run_id == target.run_id || (delta_pct.abs() <= 1e-9 && max_offset <= 1e-9) {
        if lang == "ja" {
            md.push_str(&format!(
                "**差分なし（0.00 pp / {}）:** 基準 A（`{}`）と対象 B（`{}`）の結果は完全に一致しています。\n",
                format_money(0.0, ccy),
                baseline.run_id,
                target.run_id
            ));
        } else {
            md.push_str(&format!(
                "**Zero difference (0.000000 pp / {}):** Baseline A (`{}`) and Target B (`{}`) have identical outcomes.\n",
                format_money(0.0, ccy),
                baseline.run_id,
                target.run_id
            ));
        }
    } else if delta_pct.abs() <= 1e-6 && max_offset > 1e-5 {
        if lang == "ja" {
            md.push_str(&format!(
                "**純変化はほぼゼロ（{delta_pp:+.6} pp / {}）** ですが、大きな相殺があります。{helped_names} の改善が {hurt_names} の悪化とほぼ相殺しました。\n",
                delta_rep.map(|v| format_signed_money(v, ccy)).unwrap_or_default()
            ));
        } else {
            md.push_str(&format!(
                "**Net change is near zero ({delta_pp:+.6} pp / {})**, masking large offsetting moves: improvements in {helped_names} nearly offset declines in {hurt_names}.\n",
                delta_rep.map(|v| format_signed_money(v, ccy)).unwrap_or_default()
            ));
        }
    } else if delta_rep
        .is_some_and(|d| d * delta_pct < 0.0 && is_material_delta(delta_pct, Some(d), ccy))
    {
        let money = |v: Option<f64>| v.map(|v| format_signed_money(v, ccy)).unwrap_or_default();
        let (a_s, b_s, d_s) = (money(rep_a), money(rep_b), money(delta_rep));
        let (a_pp, b_pp) = (pnl_a * 100.0, pnl_b * 100.0);
        md.push_str(&match (lang == "ja", improved) {
            (true, _) => format!(
                "**損益は {a_s}（{a_pp:+.2}%）から {b_s}（{b_pp:+.2}%）になりました。** NAV比では {delta_pp:+.6} pp {}しましたが、金額では {d_s} です。2つのケースの基準NAVが異なるためです。\n",
                if improved { "改善" } else { "悪化" }
            ),
            (false, _) => format!(
                "**P&L went from {a_s} ({a_pp:+.2}%) to {b_s} ({b_pp:+.2}%).** That is {} as a share of NAV ({delta_pp:+.6} percentage points) but {d_s} in money, because the two cases start from different NAVs.\n",
                if improved { "better" } else { "worse" }
            ),
        });
    } else if pnl_a < 0.0 && pnl_b < 0.0 {
        md.push_str(&if lang == "ja" {
            format!(
                "**損失は {abs_a_str} から {abs_b_str} へ {abs_d_str}（NAV比 {delta_pp:+.6} pp）{}しました。**{movers}\n",
                if improved { "縮小" } else { "拡大" }
            )
        } else {
            format!(
                "**The loss {} by {abs_d_str}, from {abs_a_str} to {abs_b_str}** ({delta_pp:+.6} percentage points of NAV).{movers}\n",
                if improved { "narrowed" } else { "deepened" }
            )
        });
    } else if pnl_a * pnl_b < 0.0 {
        md.push_str(&match (lang == "ja", improved) {
            (true, true) => format!(
                "**{abs_a_str} の損失から {abs_b_str} の利益に転じました**（変化 +{abs_d_str}、NAV比 {delta_pp:+.6} pp）。{movers}\n"
            ),
            (true, false) => format!(
                "**{abs_a_str} の利益から {abs_b_str} の損失に転じました**（変化 -{abs_d_str}、NAV比 {delta_pp:+.6} pp）。{movers}\n"
            ),
            (false, true) => format!(
                "**A loss of {abs_a_str} became a gain of {abs_b_str}**, a change of +{abs_d_str} ({delta_pp:+.6} percentage points of NAV).{movers}\n"
            ),
            (false, false) => format!(
                "**A gain of {abs_a_str} became a loss of {abs_b_str}**, a change of -{abs_d_str} ({delta_pp:+.6} percentage points of NAV).{movers}\n"
            ),
        });
    } else {
        let sign_d = delta_rep
            .map(|v| format_signed_money(v, ccy))
            .unwrap_or_else(|| format!("{delta_pp:+.6} pp"));
        if lang == "ja" {
            md.push_str(&format!(
                "**ポートフォリオ損益の変化: {sign_d}（{delta_pp:+.6} pp）**（A: {:+.2}% → B: {:+.2}%）。\n",
                pnl_a * 100.0,
                pnl_b * 100.0
            ));
        } else {
            md.push_str(&format!(
                "**Portfolio P&L changed by {sign_d} ({delta_pp:+.6} pp)** (A: {:+.2}% → B: {:+.2}%).\n",
                pnl_a * 100.0,
                pnl_b * 100.0
            ));
        }
    }

    // Comparability callout
    if comparability.is_identical_inputs {
        md.push_str(if lang == "ja" {
            "- *比較前提:* 保有構成・市場ショック・NAV・日付・モデルは完全に同一で、経済的な変更はありません。\n"
        } else {
            "- *What changed:* No economic or assumption changes — scope, holdings, factor shocks, NAV, dates, horizon, and model are identical.\n"
        });
        for lock_note in &comparability.lock_only_differences {
            md.push_str(&format!("  - {lock_note}\n"));
        }
    } else if comparability.only_shocks_changed {
        md.push_str(if lang == "ja" {
            "- *比較前提:* ファクターショックのみが変更されました（対象ポートフォリオ・保有比率・NAV・価格基準日・為替・ホライズン・モデルは同一）。\n"
        } else {
            "- *What changed:* Only factor shocks changed; scope, holdings, NAV, pricing/FX/factor dates, horizon, and model are identical.\n"
        });
    } else if !comparability.differences.is_empty() {
        md.push_str(&format!(
            "- *{}* {}\n",
            if lang == "ja" {
                "比較条件の差異:"
            } else {
                "Comparability differences:"
            },
            comparability.differences.join(" · ")
        ));
        if let (Some(sz), Some(rt), Some(cm)) = (
            comparability.nav_size_effect_reporting,
            comparability.return_change_effect_reporting,
            comparability.common_nav_delta_reporting,
        ) {
            let (sz, rt, cm) = (
                format_signed_money(sz, ccy),
                format_signed_money(rt, ccy),
                format_signed_money(cm, ccy),
            );
            md.push_str(&if lang == "ja" {
                format!("  - NAV差の分解: 規模効果 {sz} + リターン変化 {rt} · 同一NAV換算の差（AのNAV基準）: {cm}\n")
            } else {
                format!("  - NAV bridge: size effect {sz} + return change {rt} · Common-NAV delta (on A's NAV): {cm}\n")
            });
        }
        if let (Some(al), Some(sh), Some(ir)) = (
            comparability.allocation_effect_pct,
            comparability.shock_effect_pct,
            comparability.interaction_residual_pct,
        ) {
            let drift_suffix = comparability
                .model_drift_pct
                .filter(|d| d.abs() > 1e-10)
                .map(|d| {
                    if lang == "ja" {
                        format!(" · 再推定ドリフト {:+.6} pp", d * 100.0)
                    } else {
                        format!(" · model re-estimation drift {:+.6} pp", d * 100.0)
                    }
                })
                .unwrap_or_default();
            if lang == "ja" {
                md.push_str(&format!(
                    "  - 構成比 vs ショック分解: 配分効果 {:+.4} pp + ショック効果 {:+.4} pp + 交互作用 {:+.4} pp{drift_suffix}\n",
                    al * 100.0,
                    sh * 100.0,
                    ir * 100.0
                ));
            } else {
                md.push_str(&format!(
                    "  - Holdings bridge: allocation effect {:+.4} pp + shock effect {:+.4} pp + interaction {:+.4} pp{drift_suffix}\n",
                    al * 100.0,
                    sh * 100.0,
                    ir * 100.0
                ));
            }
        } else if let Some(reason) = &comparability.unavailable_reason {
            md.push_str(&format!("  - {reason}\n"));
        }
    }

    // Ranked Holdings Breakdown
    if !holdings.rows.is_empty() {
        md.push_str(&format!("\n**{} ({ccy}):**\n", holdings.label));
        for (idx, r) in holdings.rows.iter().enumerate() {
            let money_s = r
                .delta_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", r.delta_pct * 100.0));
            let extra = if r.group_kind == "other" && !r.children.is_empty() {
                let kids: Vec<String> = r.children.iter().map(|c| c.label.clone()).collect();
                if lang == "ja" {
                    format!("（内訳展開可: {}）", kids.join(", "))
                } else {
                    format!(" (expandable to {})", kids.join(", "))
                }
            } else if r.contrarian {
                if lang == "ja" {
                    " [全体と逆方向]"
                } else {
                    " [opposite to net improvement/move]"
                }
                .to_string()
            } else {
                String::new()
            };
            md.push_str(&format!(
                "{}. **{}**: **{}** ({:+.4} pp){extra}\n",
                idx + 1,
                r.label,
                money_s,
                r.delta_pct * 100.0
            ));
        }
    }

    // Direct Factor Breakdown (independently reconciled)
    if !factors_direct.rows.is_empty() {
        md.push_str(&format!("\n**{} ({ccy}):**\n", factors_direct.label));
        for r in &factors_direct.rows {
            let money_s = r
                .delta_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", r.delta_pct * 100.0));
            md.push_str(&format!(
                "- **{}**: **{}** ({:+.4} pp)\n",
                r.label,
                money_s,
                r.delta_pct * 100.0
            ));
        }
        let sum_m = delta_rep
            .map(|v| format_signed_money(v, ccy))
            .unwrap_or_else(|| format!("{delta_pp:+.4} pp"));
        if lang == "ja" {
            md.push_str(&format!(
                "- *検算:* 銘柄別合計と直接ファクター別合計はそれぞれ独立に **{sum_m}**（{delta_pp:+.6} pp）に一致します（両者を合算しないでください）。\n"
            ));
        } else {
            md.push_str(&format!(
                "- *Reconciliation:* Both the holdings breakdown and direct factor breakdown independently sum to **{sum_m}** ({delta_pp:+.6} pp); never add the two totals together.\n"
            ));
        }
    }

    if let Some(sh) = factors_shapley {
        if !sh.rows.is_empty() {
            let top_sh: Vec<String> = sh
                .rows
                .iter()
                .take(4)
                .map(|r| {
                    format!(
                        "{}: {}",
                        r.label,
                        r.delta_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format!("{:+.4} pp", r.delta_pct * 100.0))
                    )
                })
                .collect();
            md.push_str(&format!(
                "\n**{}:** {} — *{}*\n",
                sh.label,
                top_sh.join(" · "),
                sh.method_note
            ));
        }
    }

    if !driver_differences.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**変更された前提:**\n"
        } else {
            "\n**Changed Assumptions:**\n"
        });
        for d in driver_differences {
            md.push_str(&format!(
                "- `{}` ({}): {} → {}{}\n",
                d.key,
                d.label,
                d.before_display,
                d.after_display,
                if d.locked { " [LOCKED]" } else { "" }
            ));
        }
    }

    push_case_list(&mut md, summaries, ccy, lang);

    md
}

fn capitalize(phrase: &str) -> String {
    let mut chars = phrase.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn missing_pnl_note(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    lang: &str,
) -> String {
    let missing: Vec<String> = [baseline, target]
        .iter()
        .filter(|r| run_total_pnl(r).is_none())
        .map(|r| format!("{} (`{}`)", r.branch_label, r.run_id))
        .collect();
    if lang == "ja" {
        format!(
            "変化を計算できません。シナリオ損益の記録がないケース: {}（0としては扱いません）。",
            missing.join("、")
        )
    } else {
        format!(
            "No change can be computed: {} has no recorded scenario P&L (it is not treated as zero).",
            missing.join(" and ")
        )
    }
}

fn push_case_list(md: &mut String, summaries: &[AnalysisRunSummary], ccy: &str, lang: &str) {
    if summaries.len() <= 2 {
        return;
    }
    let ja = lang == "ja";
    md.push_str(if ja {
        "\n**全ケース一覧:**\n"
    } else {
        "\n**All Compared Cases:**\n"
    });
    let base = summaries[0].headline_pct;
    for (idx, s) in summaries.iter().enumerate() {
        let result = match s.headline_pct {
            Some(p) => {
                let money = s
                    .headline_reporting
                    .map(|v| format_signed_money(v, ccy))
                    .unwrap_or_else(|| if ja { "NAVなし" } else { "NAV unavailable" }.to_string());
                format!("**{:.2}%** ({money})", p * 100.0)
            }
            None => if ja {
                "損益の記録なし"
            } else {
                "P&L not recorded"
            }
            .to_string(),
        };
        let versus = match (idx, base.zip(s.headline_pct)) {
            (0, _) => if ja { " · 基準" } else { " · Baseline" }.to_string(),
            (_, Some((b, p))) if ja => format!(" · 基準比 {:+.2} pp", (p - b) * 100.0),
            (_, Some((b, p))) => format!(" · {:+.2} pp vs baseline", (p - b) * 100.0),
            (_, None) => String::new(),
        };
        md.push_str(&format!(
            "- **{}** (`{}`): {result}{versus}\n",
            s.branch_label, s.run_id
        ));
    }
}

/// Explain a clicked/asked holding or factor bar on an ordered A -> B comparison
/// (e.g., "Why did NVDA get worse while the whole book improved?"). Strictly read-only ($0).
pub fn explain_comparison_mark(
    cmp: &AnalysisComparisonResponse,
    mark_id: &str,
    lang: &str,
) -> Option<(String, Vec<TraceableFact>)> {
    let norm_id = mark_id.trim().to_ascii_uppercase();
    let (kind, stripped) = match norm_id.split_once(':') {
        Some((kind @ ("FACTOR" | "SHAPLEY"), key)) => (kind, key),
        _ => ("", norm_id.as_str()),
    };
    let ccy = &cmp.reporting_currency;
    let total_d_pct = cmp.headline_delta_pct?;
    let total_d_rep = cmp.headline_delta_reporting;

    let find = |breakdown: &Option<ComparisonBreakdownView>| {
        breakdown.as_ref().and_then(|b| {
            b.all_rows
                .iter()
                .find(|r| {
                    r.key.eq_ignore_ascii_case(stripped) || r.id.eq_ignore_ascii_case(&norm_id)
                })
                .cloned()
        })
    };
    // A ticker and a factor can share a name (SPY, GLD), so the prefix decides which one is meant.
    let table = match kind {
        "SHAPLEY" => &cmp.factors_shapley_breakdown,
        _ => &cmp.factors_direct_breakdown,
    };
    let row = match kind {
        "" => find(&cmp.holdings_breakdown).or_else(|| find(table)),
        _ => find(table),
    };
    let Some(row) = row else {
        if kind.is_empty() || factor_by_name(stripped).is_none() {
            return None;
        }
        let md = if table.is_none() && lang == "ja" {
            format!(
                "`{stripped}` ファクターの寄与は両方のケースには記録されていないため、変化額を示せません（読取専用・$0）。\n"
            )
        } else if table.is_none() {
            format!(
                "The `{stripped}` factor contribution is not recorded for both cases, so its share of the change cannot be shown (read-only · $0).\n"
            )
        } else if lang == "ja" {
            format!(
                "`{stripped}` ファクターの寄与は、基準 A と対象 B で変わっていません。変化の要因には含まれません（読取専用・$0）。\n"
            )
        } else {
            format!(
                "The `{stripped}` factor contributed the same amount in Baseline A and Target B, so none of the change came from it (read-only · $0).\n"
            )
        };
        return Some((md, Vec::new()));
    };

    let a_m = row
        .baseline_reporting
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format!("{:+.4}%", row.baseline_pct * 100.0));
    let b_m = row
        .target_reporting
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format!("{:+.4}%", row.target_pct * 100.0));
    let d_m = row
        .delta_reporting
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format!("{:+.4} pp", row.delta_pct * 100.0));
    let book_m = total_d_rep
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format!("{:+.4} pp", total_d_pct * 100.0));

    let mut md = String::new();
    if lang == "ja" {
        md.push_str(&format!(
            "### `{}` の変化要因分析（読取専用・$0・{ccy}）\n",
            row.label
        ));
        md.push_str(&format!(
            "- **基準 A → 対象 B:** {a_m} ({:+.4}%) → {b_m} ({:+.4}%)\n",
            row.baseline_pct * 100.0,
            row.target_pct * 100.0
        ));
        md.push_str(&format!(
            "- **変化 (B − A):** **{d_m}**（**{:+.6} pp**） · ポートフォリオ全体: **{book_m}**（{:+.6} pp）\n",
            row.delta_pct * 100.0,
            total_d_pct * 100.0
        ));
        if row.contrarian {
            md.push_str(&if total_d_pct > 0.0 {
                format!("- **逆方向の動き:** ポートフォリオ全体が改善する一方で、`{}` は悪化（相殺要因）しました。全体の改善を牽引したのはほかの要因です。\n", row.label)
            } else {
                format!("- **逆方向の動き:** ポートフォリオ全体が悪化する一方で、`{}` は改善し、悪化の一部を相殺しました。全体の悪化を招いたのはほかの要因です。\n", row.label)
            });
        }
    } else {
        md.push_str(&format!(
            "### Why `{}` Moved ({} · Read-Only · $0)\n",
            row.label, ccy
        ));
        md.push_str(&format!(
            "- **Baseline A → Target B:** {a_m} ({:+.4}%) → {b_m} ({:+.4}%)\n",
            row.baseline_pct * 100.0,
            row.target_pct * 100.0
        ));
        md.push_str(&format!(
            "- **Change (B − A):** **{d_m}** (**{:+.6} pp**) vs. whole portfolio **{book_m}** ({:+.6} pp)\n",
            row.delta_pct * 100.0,
            total_d_pct * 100.0
        ));
        if row.contrarian {
            md.push_str(&format!(
                "- **Contrarian Offset:** `{}` moved **opposite** to the overall portfolio change ({book_m}); it {}.\n",
                row.label,
                if total_d_pct > 0.0 {
                    "was an adverse offset rather than a driver of the improvement"
                } else {
                    "improved and cushioned part of the decline rather than causing it"
                }
            ));
        }
    }

    let nav_unit = if lang == "ja" { "NAV比" } else { "of NAV" };
    let mut calc_rows = vec![
        TraceableCalculationRow {
            item: if lang == "ja" {
                format!("{}（基準 A）", row.label)
            } else {
                format!("{} (Case A)", row.label)
            },
            value: row.baseline_reporting.unwrap_or(row.baseline_pct),
            display: a_m,
            detail: format!("{:+.4}% {nav_unit}", row.baseline_pct * 100.0),
        },
        TraceableCalculationRow {
            item: if lang == "ja" {
                format!("{}（対象 B）", row.label)
            } else {
                format!("{} (Case B)", row.label)
            },
            value: row.target_reporting.unwrap_or(row.target_pct),
            display: b_m,
            detail: format!("{:+.4}% {nav_unit}", row.target_pct * 100.0),
        },
        TraceableCalculationRow {
            item: format!("{} (B − A)", row.label),
            value: row.delta_reporting.unwrap_or(row.delta_pct),
            display: d_m.clone(),
            detail: format!("{:+.6} pp {nav_unit}", row.delta_pct * 100.0),
        },
    ];

    // The two factor methods each reconcile on their own scale, so a conditional Shapley mark never
    // lists direct contributions as its counterparts.
    if row.group_kind == "factor_direct" {
        if let Some(ref fb) = cmp.factors_direct_breakdown {
            let others: Vec<&ComparisonBridgeRow> = fb
                .all_rows
                .iter()
                .filter(|r| {
                    !r.key.eq_ignore_ascii_case(&row.key)
                        && is_material_delta(r.delta_pct, r.delta_reporting, ccy)
                })
                .collect();
            if !others.is_empty() {
                md.push_str(if lang == "ja" {
                    "\n**その他の直接ファクター寄与（相殺・合算内訳）:**\n"
                } else {
                    "\n**Other Direct Factor Offsets (Reconciling to Total Change):**\n"
                });
                for o in &others {
                    let om = o
                        .delta_reporting
                        .map(|v| format_signed_money(v, ccy))
                        .unwrap_or_else(|| format!("{:+.4} pp", o.delta_pct * 100.0));
                    md.push_str(&format!(
                        "- `{}` ({}): **{om}** ({:+.4} pp)\n",
                        o.key,
                        o.label,
                        o.delta_pct * 100.0
                    ));
                    calc_rows.push(TraceableCalculationRow {
                        item: format!("{} ({})", o.label, o.key),
                        value: o.delta_reporting.unwrap_or(o.delta_pct),
                        display: om,
                        detail: format!("{:+.6} pp {nav_unit}", o.delta_pct * 100.0),
                    });
                }
                if lang == "ja" {
                    md.push_str(&format!(
                        "- **直接ファクター純合計:** **{book_m}**（{:+.6} pp、表示通貨 `{ccy}` 維持・前提変更なし）\n",
                        total_d_pct * 100.0
                    ));
                } else {
                    md.push_str(&format!(
                        "- **Net Direct Factor Total:** **{book_m}** ({:+.6} pp; display currency `{ccy}` unchanged, zero assumption edits)\n",
                        total_d_pct * 100.0
                    ));
                }
            }
        }
        if let Some(ref sh) = cmp.factors_shapley_breakdown {
            if let Some(sh_row) = sh
                .all_rows
                .iter()
                .find(|r| r.key.eq_ignore_ascii_case(&row.key))
            {
                let shm = sh_row
                    .delta_reporting
                    .map(|v| format_signed_money(v, ccy))
                    .unwrap_or_else(|| format!("{:+.4} pp", sh_row.delta_pct * 100.0));
                if lang == "ja" {
                    md.push_str(&format!(
                        "- **条件付きShapley寄与（別枠表示）:** `{}` = **{shm}**（{:+.4} pp；相関ファクター配分を含むため直接寄与と区別）\n",
                        sh_row.label,
                        sh_row.delta_pct * 100.0
                    ));
                } else {
                    md.push_str(&format!(
                        "- **Conditional Shapley (Separate Correlated Attribution):** `{}` = **{shm}** ({:+.4} pp; reported separately from direct modeled shock attribution)\n",
                        sh_row.label,
                        sh_row.delta_pct * 100.0
                    ));
                }
            }
        }
    }

    if !row.factor_terms.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**この銘柄のファクター別寄与変化:**\n"
        } else {
            "\n**Factor Terms Driving This Holding's Change:**\n"
        });
        for ft in &row.factor_terms {
            let fm = ft
                .delta_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", ft.delta_pct * 100.0));
            let rng = match (&ft.shock_before_display, &ft.shock_after_display) {
                (Some(a), Some(b)) => format!(" ({a} → {b})"),
                _ => String::new(),
            };
            md.push_str(&format!(
                "- `{}` ({}): **{fm}** ({:+.4} pp){rng}\n",
                ft.factor,
                ft.label,
                ft.delta_pct * 100.0
            ));
            calc_rows.push(TraceableCalculationRow {
                item: format!("{} via {}", row.label, ft.factor),
                value: ft.delta_reporting.unwrap_or(ft.delta_pct),
                display: fm,
                detail: format!("{:+.4} pp{rng}", ft.delta_pct * 100.0),
            });
        }
    }

    // Derive exact calculation formula strictly from the inputs that actually changed!
    // Never emit a shock-only formula when shocks are identical (e.g. A -> C PLTR trim).
    let comp = cmp.comparability.as_ref();
    let only_shocks = comp.is_some_and(|c| c.only_shocks_changed);
    let same_shocks = comp.is_some_and(|c| c.same_shocks);
    let same_holdings = comp.is_some_and(|c| c.same_holdings);
    let nav_a_opt = comp.and_then(|c| c.nav_baseline_reporting);
    let nav_b_opt = comp.and_then(|c| c.nav_target_reporting);

    let eq_display = match (
        row.target_reporting,
        row.baseline_reporting,
        row.delta_reporting,
    ) {
        (Some(tb), Some(ba), Some(dr)) => format!(
            "{} − ({}) = {} ({:+.6} pp)",
            format_signed_money(tb, ccy),
            format_signed_money(ba, ccy),
            format_signed_money(dr, ccy),
            row.delta_pct * 100.0
        ),
        _ => format!(
            "{:+.4}% − ({:+.4}%) = {:+.6} pp",
            row.target_pct * 100.0,
            row.baseline_pct * 100.0,
            row.delta_pct * 100.0
        ),
    };

    if !row.group_kind.starts_with("factor") && same_shocks && !same_holdings {
        let wa = row.baseline_weight.unwrap_or(0.0);
        let wb = row.target_weight.unwrap_or(0.0);
        let ret_a = if wa.abs() > 1e-8 {
            Some(row.baseline_pct / wa)
        } else {
            None
        };
        let ret_b = if wb.abs() > 1e-8 {
            Some(row.target_pct / wb)
        } else {
            None
        };
        let ret_note_en = match (ret_a, ret_b) {
            (Some(ra), Some(_)) => format!("standalone modeled return {:+.4}%", ra * 100.0),
            (None, Some(rb)) => {
                format!("standalone modeled return {:+.4}% (new entry)", rb * 100.0)
            }
            (Some(ra), None) => {
                format!("standalone modeled return {:+.4}% (full exit)", ra * 100.0)
            }
            (None, None) => "standalone return unavailable (zero weight on both sides)".to_string(),
        };
        let ret_note_ja = match (ret_a, ret_b) {
            (Some(ra), Some(_)) => format!("銘柄単体リターン {:+.4}%", ra * 100.0),
            (None, Some(rb)) => format!("銘柄単体リターン {:+.4}%（新規組入）", rb * 100.0),
            (Some(ra), None) => format!("銘柄単体リターン {:+.4}%（全額売却）", ra * 100.0),
            (None, None) => "銘柄単体リターンなし（両側ウェイト0）".to_string(),
        };
        if lang == "ja" {
            md.push_str(&format!(
                "- **計算式（ショック同一・保有比率変更）:** 対象NAV × 対象寄与率 − 基準NAV × 基準寄与率 = **{eq_display}**\n"
            ));
            md.push_str(&format!(
                "- **保有ウェイト変化:** {:.2}% → {:.2}%（差 {:+.2} pp · {ret_note_ja}；ショック変化は 0）\n",
                wa * 100.0,
                wb * 100.0,
                (wb - wa) * 100.0
            ));
        } else {
            md.push_str(&format!(
                "- **Calculation (identical shocks, allocation change):** target NAV × target contribution fraction − baseline NAV × baseline contribution fraction = **{eq_display}**\n"
            ));
            md.push_str(&format!(
                "- **Position weight change:** {:.2}% → {:.2}% ({:+.2} pp · {ret_note_en}; factor shock change = 0)\n",
                wa * 100.0,
                wb * 100.0,
                (wb - wa) * 100.0
            ));
        }
        calc_rows.push(TraceableCalculationRow {
            item: if lang == "ja" {
                format!("{} ウェイト変化", row.label)
            } else {
                format!("{} weight change", row.label)
            },
            value: wb - wa,
            display: format!("{:.2}% → {:.2}%", wa * 100.0, wb * 100.0),
            detail: if lang == "ja" {
                ret_note_ja
            } else {
                ret_note_en
            },
        });
    } else if !row.group_kind.starts_with("factor") {
        if lang == "ja" {
            md.push_str(&format!(
                "- **計算式:** 対象NAV × 対象寄与率 − 基準NAV × 基準寄与率 = **{eq_display}**\n"
            ));
        } else {
            md.push_str(&format!(
                "- **Calculation:** target NAV × target contribution fraction − baseline NAV × baseline contribution fraction = **{eq_display}**\n"
            ));
        }
    }

    let derived_formula = if row.group_kind == "factor_shapley" {
        format!(
            "ConditionalShapleyDelta_f = NAV_B * by_factor_conditional_shapley_B(f) - NAV_A * by_factor_conditional_shapley_A(f) = {eq_display}"
        )
    } else if row.group_kind.starts_with("factor") {
        format!(
            "DirectFactorDelta_f = NAV_B * by_factor_naive_B(f) - NAV_A * by_factor_naive_A(f) = {eq_display}"
        )
    } else if same_shocks && !same_holdings {
        let nav_s = match (nav_b_opt, nav_a_opt) {
            (Some(nb), Some(na)) if (nb - na).abs() <= 1e-4 => {
                format!("NAV = {}", format_money(nb, ccy))
            }
            (Some(nb), Some(na)) => {
                format!(
                    "NAV_B = {}, NAV_A = {}",
                    format_money(nb, ccy),
                    format_money(na, ccy)
                )
            }
            _ => "contribution fractions".to_string(),
        };
        format!(
            "Delta_i = NAV_B * target_contribution_fraction(i) - NAV_A * baseline_contribution_fraction(i) = {eq_display} ({nav_s}; identical factor shocks, pure allocation change)"
        )
    } else if only_shocks {
        format!(
            "Delta_i = NAV_B * target_contribution_fraction(i) - NAV_A * baseline_contribution_fraction(i) = Sum_f(NAV * w_i * beta_{{i,f}} * (shock_B(f) - shock_A(f))) = {eq_display}"
        )
    } else {
        format!(
            "Delta_i = NAV_B * target_contribution_fraction(i) - NAV_A * baseline_contribution_fraction(i) = {eq_display} (separate contribution fraction delta = {:+.6} pp)",
            row.delta_pct * 100.0
        )
    };

    let facts = vec![TraceableFact {
        label: format!("{} change (B − A · {ccy})", row.label),
        value_display: format!("{d_m} ({:+.6} pp)", row.delta_pct * 100.0),
        run_id: cmp
            .target_run_id
            .clone()
            .unwrap_or_else(|| cmp.chart.run_id.clone()),
        metric: "comparison_mark_delta".to_string(),
        formula: derived_formula,
        denominator: cmp
            .comparability
            .as_ref()
            .and_then(|c| c.nav_target_reporting)
            .map(|n| format!("Pinned NAV {}", format_money(n, ccy))),
        sign_convention: "Negative = deeper loss (worse); Positive = smaller loss (better)"
            .to_string(),
        currency: ccy.clone(),
        horizon: cmp.chart.provenance.horizon.clone(),
        exclusions: Vec::new(),
        rows: calc_rows,
    }];

    Some((md, facts))
}

/// Change per account, from each case's own positions and NAV. Markdown to append to an A -> B answer.
pub fn describe_change_by_account(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    cmp: &AnalysisComparisonResponse,
    lang: &str,
) -> String {
    let ja = lang == "ja";
    let ccy = &cmp.reporting_currency;
    let same_scope = cmp.comparability.as_ref().is_some_and(|c| c.same_scope);
    let (shares_a, shares_b, borrowed) = match (
        account_shares_by_ticker(baseline),
        account_shares_by_ticker(target),
    ) {
        (Some(a), Some(b)) => (a, b, false),
        (Some(s), None) | (None, Some(s)) if same_scope => (s.clone(), s, true),
        _ => {
            return if ja {
                "\n> *口座別集計不可:* このランはウェイト基準（単一・仮想構成比）のため、複数口座の保有明細データがありません。口座別に集計するには保存済みの複数口座ポートフォリオまたはグループを選択してください。\n"
            } else {
                "\n> *Account grouping unavailable:* This run is weights-only (`holdings_basis = hypothetical_weights`) with no recorded account-level positions. Select a saved multi-account portfolio or household group to break changes down by account.\n"
            }
            .to_string();
        }
    };
    let Some(total_pct) = cmp.headline_delta_pct else {
        return String::new();
    };
    let by_a = split_by_account(&run_map_f64(baseline, "by_ticker_total"), &shares_a, lang);
    let by_b = split_by_account(&run_map_f64(target, "by_ticker_total"), &shares_b, lang);
    let navs = run_nav_in_ccy(baseline, ccy).zip(run_nav_in_ccy(target, ccy));

    let mut accounts: Vec<&String> = by_a.keys().chain(by_b.keys()).collect();
    accounts.sort();
    accounts.dedup();
    let mut md = if ja {
        "\n**口座別グループ集計:**\n"
    } else {
        "\n**Grouped by Account (from recorded multi-account positions):**\n"
    }
    .to_string();
    let mut push = |label: &str, pct: f64, money: Option<f64>| {
        let money = money
            .map(|v| format!("**{}** ", format_signed_money(v, ccy)))
            .unwrap_or_default();
        md.push_str(&format!("- {label}: {money}({:+.4} pp)\n", pct * 100.0));
    };
    let (mut sum_pct, mut sum_money) = (0.0, 0.0);
    for account in accounts {
        let a = by_a.get(account).copied().unwrap_or(0.0);
        let b = by_b.get(account).copied().unwrap_or(0.0);
        let money = navs.map(|(nav_a, nav_b)| b * nav_b - a * nav_a);
        sum_pct += b - a;
        sum_money += money.unwrap_or(0.0);
        push(&format!("`{account}`"), b - a, money);
    }
    let rest_pct = total_pct - sum_pct;
    let rest_money = cmp.headline_delta_reporting.map(|t| t - sum_money);
    if is_material_delta(rest_pct, rest_money, ccy) {
        let label = if ja {
            "口座に割り当てられない分（手数料・残差）"
        } else {
            "Not attributable to an account (fees, residual)"
        };
        push(label, rest_pct, rest_money);
    }
    if borrowed {
        md.push_str(if ja {
            "> *注:* 一方のケースは構成比のみで口座の明細がないため、もう一方のケースの口座別保有割合で按分しています。どの口座で売買するかは決めていません。\n"
        } else {
            "> *Note:* one case records weights only, so its changes are split using the other case's account shares of each holding. It does not say which account would trade.\n"
        });
    }
    md
}

/// Explain a single run's ranked Top-N holdings + Other in the exact requested display currency
/// (e.g. "元のケースで損失への寄与が最も大きい銘柄は？上位2銘柄とその他に分けて、シンガポールドルで教えて。").
/// Never emits a spurious identity FX conversion note when `run.reporting_currency == ccy`.
pub fn explain_single_run_ranked(
    run: &AnalysisRunRecord,
    top_n: usize,
    ranking_mode: Option<&str>,
    ccy: &str,
    lang: &str,
) -> (String, Vec<TraceableFact>, AnalysisChartSpec) {
    let nav_c = run_nav_in_ccy(run, ccy);
    let total_pnl = run_total_pnl(run).unwrap_or(0.0);
    let by_tk = run_map_f64(run, "by_ticker_total");
    let mut items: Vec<(String, f64)> = by_tk.into_iter().collect();
    rank_contributions(&mut items, ranking_mode, |i| i.1, |i| i.0.clone());

    let limit = top_n.max(1).min(items.len().max(1));
    let head = &items[..limit.min(items.len())];
    let tail = if limit < items.len() {
        &items[limit..]
    } else {
        &[]
    };
    let other_sum: f64 = tail.iter().map(|(_, v)| *v).sum();

    let mut md = String::new();
    let total_m = nav_c
        .map(|n| format_signed_money(total_pnl * n, ccy))
        .unwrap_or_else(|| format!("{:+.2}%", total_pnl * 100.0));
    if lang == "ja" {
        md.push_str(&format!(
            "### {}（`{}`）の損失寄与ランキング（上位{limit}銘柄＋その他 · {ccy}）\n",
            run.branch_label, run.run_id
        ));
        md.push_str(&format!(
            "- **ポートフォリオ合計損益:** **{total_m}**（{:+.2}%）\n\n",
            total_pnl * 100.0
        ));
    } else {
        md.push_str(&format!(
            "### Top {limit} Contributors + Other — {} (`{}` · {ccy})\n",
            run.branch_label, run.run_id
        ));
        md.push_str(&format!(
            "- **Total Portfolio Scenario P&L:** **{total_m}** ({:+.2}%)\n\n",
            total_pnl * 100.0
        ));
    }

    let mut rows = Vec::new();
    for (idx, (tk, v)) in head.iter().enumerate() {
        let m_s = nav_c
            .map(|n| format_signed_money(v * n, ccy))
            .unwrap_or_else(|| format!("{:+.2}%", v * 100.0));
        let share = if total_pnl.abs() > 1e-9 {
            (*v / total_pnl) * 100.0
        } else {
            0.0
        };
        let nav_lbl = if lang == "ja" { "NAV比" } else { "of NAV" };
        let tot_lbl = if lang == "ja" {
            "全体比"
        } else {
            "of total"
        };
        md.push_str(&format!(
            "{}. **{}**: **{}** ({:+.2}% {nav_lbl} · {:.1}% {tot_lbl})\n",
            idx + 1,
            tk,
            m_s,
            v * 100.0,
            share
        ));
        rows.push(TraceableCalculationRow {
            item: tk.clone(),
            value: nav_c.map(|n| v * n).unwrap_or(*v),
            display: format!("{m_s} ({:+.2}%)", v * 100.0),
            detail: format!(
                "weight={:.2}%",
                run.holdings_weights.get(tk).copied().unwrap_or(0.0) * 100.0
            ),
        });
    }
    if !tail.is_empty() {
        let other_m = nav_c
            .map(|n| format_signed_money(other_sum * n, ccy))
            .unwrap_or_else(|| format!("{:+.2}%", other_sum * 100.0));
        let tail_names: Vec<String> = tail.iter().map(|(k, _)| k.clone()).collect();
        if lang == "ja" {
            md.push_str(&format!(
                "{}. **その他（{}銘柄: {}）**: **{}**（NAV比 {:+.2}%）\n",
                head.len() + 1,
                tail.len(),
                tail_names.join(", "),
                other_m,
                other_sum * 100.0
            ));
        } else {
            md.push_str(&format!(
                "{}. **Other ({}: {})**: **{}** ({:+.2}% of NAV)\n",
                head.len() + 1,
                tail.len(),
                tail_names.join(", "),
                other_m,
                other_sum * 100.0
            ));
        }
        rows.push(TraceableCalculationRow {
            item: format!("Other ({})", tail.len()),
            value: nav_c.map(|n| other_sum * n).unwrap_or(other_sum),
            display: format!("{other_m} ({:+.2}%)", other_sum * 100.0),
            detail: tail_names.join(", "),
        });
    }

    let facts = vec![TraceableFact {
        label: if lang == "ja" {
            format!("上位{limit}銘柄＋その他の損失寄与（{ccy}）")
        } else {
            format!("Top {limit} + Other Holding Loss Attribution ({ccy})")
        },
        value_display: format!("{total_m} ({:+.2}%)", total_pnl * 100.0),
        run_id: run.run_id.clone(),
        metric: "by_ticker_total_top_n".to_string(),
        formula:
            "Contribution_i = by_ticker_total_i * NAV_ccy; Other = Sum_{j > N}(Contribution_j)"
                .to_string(),
        denominator: nav_c.map(|n| format!("Pinned NAV {}", format_money(n, ccy))),
        sign_convention: "Negative = loss contribution; Positive = gain contribution".to_string(),
        currency: ccy.to_string(),
        horizon: run.horizon_label.clone(),
        exclusions: run.warnings.clone(),
        rows,
    }];

    let chart = build_ranked_holding_waterfall(run, ccy, limit, ranking_mode, lang);

    (md, facts, chart)
}
