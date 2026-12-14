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
    PersistedComparisonView, TraceableCalculationRow, TraceableFact, WaterfallBarPoint,
    ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::universe::factor_by_name;
use serde_json::Value;

use crate::analysis_service::{
    build_chart_spec_for_run, build_provenance, format_factor_val, format_money,
    format_signed_money, make_opaque_id, translate_run_amount,
};
use crate::errors::ApiError;

#[derive(Debug, Clone)]
pub struct CompareRequestOptions {
    pub display_currency: Option<String>,
    pub top_n: Option<usize>,
    /// `"abs_delta" | "helped_most" | "hurt_most"`
    pub ranking_mode: String,
    /// `"holding" | "factor"`
    pub group_by: String,
    /// `"direct" | "shapley"`
    pub factor_method: String,
    pub expand_other: bool,
    pub swap: bool,
    pub selected_mark_id: Option<String>,
    pub existing_comparison_id: Option<String>,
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
            lang: "en".to_string(),
        }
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

fn holdings_equal(a: &IndexMap<String, f64>, b: &IndexMap<String, f64>) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .all(|(k, &va)| b.get(k).is_some_and(|&vb| (va - vb).abs() <= 1e-7))
}

struct ComparabilityContext<'a> {
    baseline: &'a AnalysisRunRecord,
    target: &'a AnalysisRunRecord,
    pnl_a: Option<f64>,
    pnl_b: Option<f64>,
    nav_a: Option<f64>,
    nav_b: Option<f64>,
    by_tk_a: &'a IndexMap<String, f64>,
    by_tk_b: &'a IndexMap<String, f64>,
    by_fac_a: &'a IndexMap<String, f64>,
    by_fac_b: &'a IndexMap<String, f64>,
    lang: &'a str,
}

type PositionMetaTriple = (Option<String>, Option<String>, Option<String>);

fn compute_comparability(ctx: ComparabilityContext<'_>) -> ComparisonComparability {
    let ComparabilityContext {
        baseline,
        target,
        pnl_a,
        pnl_b,
        nav_a,
        nav_b,
        by_tk_a,
        by_tk_b,
        by_fac_a,
        by_fac_b,
        lang,
    } = ctx;
    let same_scope = baseline.scope_label == target.scope_label;
    let same_nav = match (nav_a, nav_b) {
        (Some(na), Some(nb)) => (na - nb).abs() <= 1e-4_f64.max(na.abs() * 1e-7),
        (None, None) => true,
        _ => false,
    };
    let same_holdings = holdings_equal(&baseline.holdings_weights, &target.holdings_weights);
    let same_pricing_date = baseline.effective_pricing_date == target.effective_pricing_date;
    let same_fx_date = baseline.effective_fx_date == target.effective_fx_date;
    let same_factor_date = baseline.effective_factor_date == target.effective_factor_date;
    let same_model_version = baseline.model_version == target.model_version;
    let same_horizon = baseline.horizon_label == target.horizon_label;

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
        diffs.push(if lang == "ja" {
            "保有銘柄または構成比が異なります（配分効果とショック効果を分離表示）".to_string()
        } else {
            "Holdings or weights differ between baseline and target (allocation vs shock bridge shown)."
                .to_string()
        });
    }
    if !same_pricing_date {
        diffs.push(format!(
            "Pricing date differs: {:?} → {:?}",
            baseline.effective_pricing_date, target.effective_pricing_date
        ));
    }
    if !same_fx_date {
        diffs.push(format!(
            "FX date differs: {:?} → {:?}",
            baseline.effective_fx_date, target.effective_fx_date
        ));
    }
    if !same_factor_date {
        diffs.push(format!(
            "Factor date differs: {:?} → {:?}",
            baseline.effective_factor_date, target.effective_factor_date
        ));
    }
    if !same_model_version {
        diffs.push(format!(
            "Model version differs: {} → {}",
            baseline.model_version, target.model_version
        ));
    }
    if !same_horizon {
        diffs.push(format!(
            "Horizon differs: {} → {}",
            baseline.horizon_label, target.horizon_label
        ));
    }

    let only_shocks_changed = same_scope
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

    // Allocation vs shock bridge when holdings differ
    let (alloc_eff, shock_eff, inter_res) = if !same_holdings {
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
            let ca = by_tk_a.get(&k).copied().unwrap_or(0.0);
            let cb = by_tk_b.get(&k).copied().unwrap_or(0.0);
            let ra = if wa.abs() > 1e-9 { ca / wa } else { 0.0 };
            let rb = if wb.abs() > 1e-9 { cb / wb } else { 0.0 };
            alloc_sum += (wb - wa) * ra;
            shock_sum += wa * (rb - ra);
        }
        let total_d = pnl_b.unwrap_or(0.0) - pnl_a.unwrap_or(0.0);
        let inter = total_d - alloc_sum - shock_sum;
        (Some(alloc_sum), Some(shock_sum), Some(inter))
    } else {
        (None, None, None)
    };

    let can_decompose_holdings =
        pnl_a.is_some() && pnl_b.is_some() && (!by_tk_a.is_empty() || !by_tk_b.is_empty());
    let can_decompose_factors =
        pnl_a.is_some() && pnl_b.is_some() && (!by_fac_a.is_empty() || !by_fac_b.is_empty());
    let unavailable_reason = if !can_decompose_holdings && !can_decompose_factors {
        Some(if lang == "ja" {
            "いずれかのランに銘柄別・ファクター別の寄与データが存在しないため、詳細な要因分解を作成できません。同一モデルで揃えた再実行をお勧めします。".to_string()
        } else {
            "One or both runs lack recorded holding/factor attribution arrays; run an aligned rerun on the current engine to inspect full bridge attribution.".to_string()
        })
    } else {
        None
    };

    ComparisonComparability {
        only_shocks_changed,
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
        differences: diffs,
        can_decompose_holdings,
        can_decompose_factors,
        unavailable_reason,
    }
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
    // Flag contrarian movers (strictly opposite sign to meaningful net change)
    for r in &mut all_rows {
        r.contrarian = total_delta_pct.abs() > 1e-8
            && r.delta_pct.abs() > 1e-8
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

        let dir_lbl = if row.delta_pct > 1e-9 {
            if lang == "ja" {
                "改善 (+)"
            } else {
                "Helped (+)"
            }
        } else if row.delta_pct < -1e-9 {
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
    if expand_other {
        deep_link_path.push_str("&expand=other");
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
        compared_run_ids: compared_ids,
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
        comparison_bridge: Some(ComparisonBridgeChartMeta {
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
        }),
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

/// Core ordered comparison engine (`baseline` A -> `target` B) shared by HTTP, MCP, Web UI,
/// MCP Apps widget, accessible tables, and exports.
pub fn compute_ordered_comparison(
    baseline_in: &AnalysisRunRecord,
    target_in: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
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

    let mut ordered_runs: Vec<AnalysisRunRecord> = vec![baseline.clone(), target.clone()];
    for r in extra_runs {
        if r.run_id != baseline.run_id && r.run_id != target.run_id {
            ordered_runs.push(r.clone());
        }
    }
    let summaries: Vec<AnalysisRunSummary> = ordered_runs
        .iter()
        .map(|r| build_run_summary(r, &ccy))
        .collect();

    let pnl_a = run_total_pnl(baseline);
    let pnl_b = run_total_pnl(target);
    let nav_a = run_nav_in_ccy(baseline, &ccy);
    let nav_b = run_nav_in_ccy(target, &ccy);
    let rep_a = pnl_a.zip(nav_a).map(|(p, n)| p * n);
    let rep_b = pnl_b.zip(nav_b).map(|(p, n)| p * n);
    let delta_pct = pnl_b.unwrap_or(0.0) - pnl_a.unwrap_or(0.0);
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
        if (b - a).abs() > 1e-8 {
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
                before_display: format_factor_val(fk, a),
                after_display: format_factor_val(fk, b),
                locked: target
                    .locked_factors
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(fk)),
                source: "comparison".to_string(),
            });
        }
    }

    let by_tk_a = run_map_f64(baseline, "by_ticker_total");
    let by_tk_b = run_map_f64(target, "by_ticker_total");
    let by_fac_a = run_map_f64(baseline, "by_factor_naive");
    let by_fac_b = run_map_f64(target, "by_factor_naive");
    let by_shap_a = run_map_f64(baseline, "by_factor_conditional_shapley");
    let by_shap_b = run_map_f64(target, "by_factor_conditional_shapley");

    let comparability = compute_comparability(ComparabilityContext {
        baseline,
        target,
        pnl_a,
        pnl_b,
        nav_a,
        nav_b,
        by_tk_a: &by_tk_a,
        by_tk_b: &by_tk_b,
        by_fac_a: &by_fac_a,
        by_fac_b: &by_fac_b,
        lang,
    });

    // Build per-holding metadata index (preserving distinct instruments/accounts/proxies)
    let mut pos_meta_b: IndexMap<String, PositionMetaTriple> = IndexMap::new();
    for p in target
        .resolved_positions
        .iter()
        .chain(baseline.resolved_positions.iter())
    {
        let key = p.ticker.trim().to_ascii_uppercase();
        pos_meta_b.entry(key).or_insert_with(|| {
            (
                p.account.clone(),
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

        let (account, instrument_id, risk_proxy) = pos_meta_b
            .get(&tk.to_ascii_uppercase())
            .cloned()
            .unwrap_or((None, None, None));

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
        make_opaque_id("ancmp", &format!("{}:{}", baseline.run_id, target.run_id))
    });

    let active_factors_view = if opts.factor_method == "shapley" {
        factors_shapley_breakdown
            .as_ref()
            .unwrap_or(&factors_direct_breakdown)
    } else {
        &factors_direct_breakdown
    };

    let holdings_chart = build_change_waterfall_chart(
        baseline,
        target,
        extra_runs,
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
    let factors_chart = build_change_waterfall_chart(
        baseline,
        target,
        extra_runs,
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

    let primary_chart = if opts.group_by == "factor" {
        factors_chart.clone()
    } else {
        holdings_chart.clone()
    };

    // Compose concise, exact, non-misleading EN/JA summary markdown
    let md = build_comparison_summary_markdown(
        baseline,
        target,
        &summaries,
        &driver_differences,
        &comparability,
        &holdings_breakdown,
        &factors_direct_breakdown,
        factors_shapley_breakdown.as_ref(),
        pnl_a.unwrap_or(0.0),
        pnl_b.unwrap_or(0.0),
        rep_a,
        rep_b,
        &ccy,
        lang,
    );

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

    let now = Utc::now();
    let persisted_view = PersistedComparisonView {
        comparison_id: comparison_id.clone(),
        analysis_id: target.analysis_id.clone(),
        baseline_run_id: baseline.run_id.clone(),
        target_run_id: target.run_id.clone(),
        baseline_hash: baseline.input_pin_hash.clone(),
        target_hash: target.input_pin_hash.clone(),
        reporting_currency: ccy.clone(),
        active_tab: if opts.group_by == "factor" {
            "factors".to_string()
        } else {
            "holdings".to_string()
        },
        top_n: opts.top_n,
        ranking_mode: Some(opts.ranking_mode.clone()),
        expand_other: opts.expand_other,
        selected_mark_id: opts.selected_mark_id.clone(),
        chart_version: 1,
        created_at: now,
        updated_at: now,
    };

    let mut warnings = baseline.warnings.clone();
    for w in &target.warnings {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }
    for d in &comparability.differences {
        if !warnings.contains(d) {
            warnings.push(d.clone());
        }
    }

    let deep_link_path = primary_chart.deep_link_path.clone();

    Ok(AnalysisComparisonResponse {
        analysis_id: target.analysis_id.clone(),
        comparison_id: Some(comparison_id),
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
        headline_delta_pct: Some(delta_pct),
        baseline_pnl_reporting: rep_a,
        target_pnl_reporting: rep_b,
        headline_delta_reporting: delta_rep,
        runs: summaries,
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
    pnl_a: f64,
    pnl_b: f64,
    rep_a: Option<f64>,
    rep_b: Option<f64>,
    ccy: &str,
    lang: &str,
) -> String {
    let delta_pct = pnl_b - pnl_a;
    let delta_pp = delta_pct * 100.0;
    let delta_rep = match (rep_a, rep_b) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };

    // Identify true helpers (+delta) and adverse offsets (-delta) so narrative NEVER misattributes
    let mut helpers: Vec<&ComparisonBridgeRow> = holdings
        .all_rows
        .iter()
        .filter(|r| r.delta_pct > 1e-8)
        .collect();
    helpers.sort_by(|a, b| b.delta_pct.total_cmp(&a.delta_pct));
    let mut hurts: Vec<&ComparisonBridgeRow> = holdings
        .all_rows
        .iter()
        .filter(|r| r.delta_pct < -1e-8)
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
                "**Net change is near zero ({delta_pp:+.6} pp / {})**, masking large offsetting moves: improvements in {helped_names} nearly offset deeper losses in {hurt_names}.\n",
                delta_rep.map(|v| format_signed_money(v, ccy)).unwrap_or_default()
            ));
        }
    } else if delta_pct > 0.0 && pnl_a < 0.0 && pnl_b < 0.0 {
        if lang == "ja" {
            md.push_str(&format!(
                "**損失は {abs_a_str} から {abs_b_str} へ {abs_d_str}（NAV比 {delta_pp:+.6} pp）縮小しました。**"
            ));
            if !helped_names.is_empty() && !hurt_names.is_empty() {
                md.push_str(&format!(
                    " {helped_names} の損失縮小が {hurt_names} の損失拡大を上回りました。\n"
                ));
            } else if !helped_names.is_empty() {
                md.push_str(&format!(
                    " {helped_names} の損失縮小が改善を牽引しました。\n"
                ));
            } else {
                md.push('\n');
            }
        } else {
            md.push_str(&format!(
                "**The loss narrowed by {abs_d_str}, from {abs_a_str} to {abs_b_str}** ({delta_pp:+.6} percentage points of NAV)."
            ));
            if !helped_names.is_empty() && !hurt_names.is_empty() {
                md.push_str(&format!(
                    " Smaller losses on {helped_names} more than offset deeper losses on {hurt_names}.\n"
                ));
            } else if !helped_names.is_empty() {
                md.push_str(&format!(
                    " Smaller losses on {helped_names} drove the improvement.\n"
                ));
            } else {
                md.push('\n');
            }
        }
    } else if delta_pct < 0.0 && pnl_b < 0.0 {
        if lang == "ja" {
            md.push_str(&format!(
                "**損失は {abs_a_str} から {abs_b_str} へ {abs_d_str}（NAV比 {delta_pp:+.6} pp）拡大しました。**"
            ));
            if !hurt_names.is_empty() && !helped_names.is_empty() {
                md.push_str(&format!(
                    " {hurt_names} の損失拡大が {helped_names} の改善を上回りました。\n"
                ));
            } else if !hurt_names.is_empty() {
                md.push_str(&format!(" {hurt_names} の損失拡大が主な要因です。\n"));
            } else {
                md.push('\n');
            }
        } else {
            md.push_str(&format!(
                "**The loss deepened by {abs_d_str}, from {abs_a_str} to {abs_b_str}** ({delta_pp:+.6} percentage points of NAV)."
            ));
            if !hurt_names.is_empty() && !helped_names.is_empty() {
                md.push_str(&format!(
                    " Deeper losses on {hurt_names} outweighed smaller losses on {helped_names}.\n"
                ));
            } else if !hurt_names.is_empty() {
                md.push_str(&format!(" Deeper losses on {hurt_names} drove the move.\n"));
            } else {
                md.push('\n');
            }
        }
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
    if comparability.only_shocks_changed {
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
            md.push_str(&format!(
                "  - NAV bridge: size effect {} + return change {} · Common-NAV delta (on A's NAV): {}\n",
                format_signed_money(sz, ccy),
                format_signed_money(rt, ccy),
                format_signed_money(cm, ccy)
            ));
        }
        if let (Some(al), Some(sh), Some(ir)) = (
            comparability.allocation_effect_pct,
            comparability.shock_effect_pct,
            comparability.interaction_residual_pct,
        ) {
            md.push_str(&format!(
                "  - Holdings bridge: allocation effect {:+.4} pp + shock effect {:+.4} pp + interaction {:+.4} pp\n",
                al * 100.0,
                sh * 100.0,
                ir * 100.0
            ));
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

    if summaries.len() > 2 {
        md.push_str(if lang == "ja" {
            "\n**全ケース一覧:**\n"
        } else {
            "\n**All Compared Cases:**\n"
        });
        let base_p = summaries[0].headline_pct.unwrap_or(0.0);
        for (idx, s) in summaries.iter().enumerate() {
            let p = s.headline_pct.unwrap_or(0.0);
            let money = s
                .headline_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| "NAV unavailable".to_string());
            md.push_str(&format!(
                "- **{}** (`{}`): **{:.2}%** ({money}){}\n",
                s.branch_label,
                s.run_id,
                p * 100.0,
                if idx == 0 {
                    " · Baseline".to_string()
                } else {
                    format!(" · {:+.2} pp vs baseline", (p - base_p) * 100.0)
                }
            ));
        }
    }

    md
}

/// Explain a clicked/asked holding or factor bar on an ordered A -> B comparison
/// (e.g., "Why did NVDA get worse while the whole book improved?"). Strictly read-only ($0).
pub fn explain_comparison_mark(
    cmp: &AnalysisComparisonResponse,
    mark_id: &str,
    lang: &str,
) -> Option<(String, Vec<TraceableFact>)> {
    let norm_id = mark_id.trim().to_ascii_uppercase();
    let stripped = norm_id
        .strip_prefix("FACTOR:")
        .or_else(|| norm_id.strip_prefix("SHAPLEY:"))
        .unwrap_or(&norm_id);
    let ccy = &cmp.reporting_currency;
    let total_d_pct = cmp.headline_delta_pct.unwrap_or(0.0);
    let total_d_rep = cmp.headline_delta_reporting;

    let row = cmp
        .holdings_breakdown
        .as_ref()
        .and_then(|b| {
            b.all_rows.iter().find(|r| {
                r.key.eq_ignore_ascii_case(stripped) || r.id.eq_ignore_ascii_case(&norm_id)
            })
        })
        .or_else(|| {
            cmp.factors_direct_breakdown.as_ref().and_then(|b| {
                b.all_rows.iter().find(|r| {
                    r.key.eq_ignore_ascii_case(stripped) || r.id.eq_ignore_ascii_case(&norm_id)
                })
            })
        })?;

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
            md.push_str("- **逆方向の動き:** ポートフォリオ全体が改善する一方で、この銘柄は悪化（相殺要因）しました。全体の改善を牽引したのは他銘柄です。\n");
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
                "- **Contrarian Offset:** `{}` moved **opposite** to the overall portfolio change ({book_m}); it was an adverse offset rather than a driver of the improvement.\n",
                row.label
            ));
        }
    }

    let mut calc_rows = vec![
        TraceableCalculationRow {
            item: format!("{} (Case A)", row.label),
            value: row.baseline_reporting.unwrap_or(row.baseline_pct),
            display: a_m,
            detail: format!("{:+.4}% of NAV", row.baseline_pct * 100.0),
        },
        TraceableCalculationRow {
            item: format!("{} (Case B)", row.label),
            value: row.target_reporting.unwrap_or(row.target_pct),
            display: b_m,
            detail: format!("{:+.4}% of NAV", row.target_pct * 100.0),
        },
        TraceableCalculationRow {
            item: format!("{} (B − A)", row.label),
            value: row.delta_reporting.unwrap_or(row.delta_pct),
            display: d_m.clone(),
            detail: format!("{:+.6} pp of NAV", row.delta_pct * 100.0),
        },
    ];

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

    let facts = vec![TraceableFact {
        label: format!("{} change (B − A · {ccy})", row.label),
        value_display: format!("{d_m} ({:+.6} pp)", row.delta_pct * 100.0),
        run_id: cmp
            .target_run_id
            .clone()
            .unwrap_or_else(|| cmp.chart.run_id.clone()),
        metric: "comparison_mark_delta".to_string(),
        formula: "Delta_i = Contribution_B(i) - Contribution_A(i) = Sum_f(w_i * beta_{i,f} * (shock_B(f) - shock_A(f)))".to_string(),
        denominator: cmp
            .comparability
            .as_ref()
            .and_then(|c| c.nav_target_reporting)
            .map(|n| format!("Pinned NAV {}", format_money(n, ccy))),
        sign_convention: "Negative = deeper loss (worse); Positive = smaller loss (better)".to_string(),
        currency: ccy.clone(),
        horizon: cmp.chart.provenance.horizon.clone(),
        exclusions: Vec::new(),
        rows: calc_rows,
    }];

    Some((md, facts))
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
    match ranking_mode {
        Some("helped_most") => {
            items.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)))
        }
        Some("largest_loss") | Some("hurt_most") => {
            items.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        }
        _ => items.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()).then_with(|| a.0.cmp(&b.0))),
    }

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
        md.push_str(&format!(
            "{}. **{}**: **{}** ({:+.2}% of NAV · {:.1}% of total)\n",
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
                "{}. **その他（{}銘柄: {}）**: **{}** ({:+.2}% of NAV)\n",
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

    let chart = build_chart_spec_for_run(
        run,
        AnalysisChartType::PnlWaterfall,
        Some(ccy),
        Some(limit),
        Some("holding"),
        None,
        lang,
        &[],
    );

    (md, facts, chart)
}
