//! Authoritative versioned `nami-chart-v1` chart specification builders shared by Web UI and MCP hosts.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde_json::Value;

use nami_core::analysis::{
    AnalysisChartSpec, AnalysisChartType, AnalysisRunRecord, ChartDataPoint, ChartProvenance,
    ChartSeries, ScatterPoint, SensitivityHeatmapCell, WaterfallBarPoint,
    ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::universe::factor_by_name;

use crate::format::{
    build_provenance, format_money, format_signed_money, make_opaque_id, translate_run_amount,
};

/// Risk ticker -> account -> share of that ticker's contribution (shares sum to one).
pub type AccountShares = IndexMap<String, IndexMap<String, f64>>;

const UNASSIGNED_ACCOUNT: &str = "";

/// Split each risk ticker between accounts by the exposure the risk engine used
/// (`reporting_market_value x risk_proxy_weights`), so a holding modeled through a proxy, and cash,
/// follow the account that owns them. Records without valuations fall back to position quantities.
/// Returns `None` when no position names an account.
pub fn account_shares_by_ticker(run: &AnalysisRunRecord) -> Option<AccountShares> {
    let mut exposure = AccountShares::new();
    let mut add = |ticker: &str, account: Option<&str>, amount: f64| {
        *exposure
            .entry(ticker.trim().to_ascii_uppercase())
            .or_default()
            .entry(account.unwrap_or(UNASSIGNED_ACCOUNT).trim().to_string())
            .or_insert(0.0) += amount;
    };
    let valued = run
        .payload
        .get("valuation_positions")
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty());
    if let Some(rows) = valued {
        for row in rows {
            let Some(value) = row.get("reporting_market_value").and_then(Value::as_f64) else {
                continue;
            };
            let account = row.get("account").and_then(Value::as_str);
            let proxies = row
                .get("risk_proxy_weights")
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty());
            if let Some(proxies) = proxies {
                for (ticker, weight) in proxies {
                    add(ticker, account, value * weight.as_f64().unwrap_or(0.0));
                }
            } else if let Some(ticker) = row.get("ticker").and_then(Value::as_str) {
                add(ticker, account, value);
            }
        }
    } else {
        for pos in &run.resolved_positions {
            add(&pos.ticker, pos.account.as_deref(), pos.quantity);
        }
    }
    if !exposure
        .values()
        .any(|accounts| accounts.keys().any(|a| a != UNASSIGNED_ACCOUNT))
    {
        return None;
    }
    // Offsetting long and short exposure nets to a contribution that no share can describe.
    exposure.retain(|_, accounts| {
        let net: f64 = accounts.values().sum();
        let gross: f64 = accounts.values().map(|v| v.abs()).sum();
        if net.abs() <= gross * 1e-9 {
            return false;
        }
        accounts.values_mut().for_each(|v| *v /= net);
        true
    });
    Some(exposure)
}

/// Sum per-ticker contributions by account; contributions no account owns are reported under the
/// localized "no account" caption.
pub fn split_by_account(
    by_ticker: &IndexMap<String, f64>,
    shares: &AccountShares,
    lang: &str,
) -> IndexMap<String, f64> {
    let unassigned = if lang == "ja" {
        "口座未設定"
    } else {
        "Unassigned"
    };
    let mut out: IndexMap<String, f64> = IndexMap::new();
    for (ticker, value) in by_ticker {
        match shares.get(&ticker.to_ascii_uppercase()) {
            Some(accounts) => {
                for (account, share) in accounts {
                    let label = if account == UNASSIGNED_ACCOUNT {
                        unassigned
                    } else {
                        account
                    };
                    *out.entry(label.to_string()).or_insert(0.0) += value * share;
                }
            }
            None => *out.entry(unassigned.to_string()).or_insert(0.0) += value,
        }
    }
    out.sort_keys();
    out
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
    let ChartFrame {
        nav_disp,
        effective_ccy,
        chart_id,
        deep_link_path,
        prov,
    } = chart_frame(run, chart_type, display_currency);

    match chart_type {
        AnalysisChartType::PnlWaterfall => build_waterfall_chart_spec(
            run,
            chart_id,
            &effective_ccy,
            nav_disp,
            top_n,
            group_by.unwrap_or("holding"),
            None,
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

struct ChartFrame {
    nav_disp: Option<f64>,
    effective_ccy: String,
    chart_id: String,
    deep_link_path: String,
    prov: ChartProvenance,
}

fn chart_frame(
    run: &AnalysisRunRecord,
    chart_type: AnalysisChartType,
    display_currency: Option<&str>,
) -> ChartFrame {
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
    ChartFrame {
        nav_disp,
        effective_ccy,
        chart_id,
        deep_link_path,
        prov,
    }
}

/// Order contributions for a Top-N list. Text and chart share it so both name the same holdings.
pub(crate) fn rank_contributions<T>(
    items: &mut [T],
    ranking_mode: Option<&str>,
    value: impl Fn(&T) -> f64,
    key: impl Fn(&T) -> String,
) {
    items.sort_by(|a, b| {
        let (va, vb) = (value(a), value(b));
        match ranking_mode {
            Some("helped_most") => vb.total_cmp(&va),
            Some("largest_loss") | Some("hurt_most") => va.total_cmp(&vb),
            _ => vb.abs().total_cmp(&va.abs()),
        }
        .then_with(|| key(a).cmp(&key(b)))
    });
}

/// P&L waterfall of one run's Top-N holdings in the order the question asked for.
pub(crate) fn build_ranked_holding_waterfall(
    run: &AnalysisRunRecord,
    ccy: &str,
    limit: usize,
    ranking_mode: Option<&str>,
    lang: &str,
) -> AnalysisChartSpec {
    let frame = chart_frame(run, AnalysisChartType::PnlWaterfall, Some(ccy));
    build_waterfall_chart_spec(
        run,
        frame.chart_id,
        &frame.effective_ccy,
        frame.nav_disp,
        Some(limit),
        "holding",
        ranking_mode,
        None,
        lang,
        frame.prov,
        frame.deep_link_path,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_waterfall_chart_spec(
    run: &AnalysisRunRecord,
    chart_id: String,
    ccy: &str,
    nav_disp: Option<f64>,
    top_n: Option<usize>,
    group_by: &str,
    ranking_mode: Option<&str>,
    selected_id: Option<&str>,
    lang: &str,
    prov: ChartProvenance,
    deep_link_path: String,
) -> AnalysisChartSpec {
    let mut warnings = run.warnings.clone();
    let account_shares = if group_by == "account" {
        account_shares_by_ticker(run)
    } else {
        None
    };
    let group_by = if group_by == "account" && account_shares.is_none() {
        warnings.push(if lang == "ja" {
            "このランには口座ごとの保有明細がないため、口座別ではなく銘柄別に表示しています。"
                .to_string()
        } else {
            "This run has no account-level positions, so contributions are shown by holding instead of by account."
                .to_string()
        });
        "holding"
    } else {
        group_by
    };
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
    } else if let Some(shares) = account_shares {
        let by_ticker: IndexMap<String, f64> = pnl
            .and_then(|p| p.get("by_ticker_total"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| v.as_f64().map(|f| (k.clone(), f)))
            .collect();
        let by_acct = split_by_account(&by_ticker, &shares, lang);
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

    rank_contributions(&mut raw_items, ranking_mode, |i| i.2, |i| i.0.clone());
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
        ordering: match ranking_mode {
            Some("helped_most") => "signed_impact_desc",
            Some("largest_loss") | Some("hurt_most") => "signed_impact_asc",
            _ => "abs_impact_desc",
        }
        .to_string(),
        color_semantics: "gain_loss_total".to_string(),
        selected_id: selected_id.map(str::to_string),
        series: Vec::new(),
        waterfall_bars: bars,
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns,
        table_rows,
        warnings,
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
    let (mut min_axis, mut max_axis) = (0.0_f64, 0.05_f64);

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
            min_axis = min_axis.min(w).min(rs);
            max_axis = max_axis.max(w).max(rs);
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
        value_domain: [min_axis * 1.15, (max_axis * 1.15).min(max_axis.max(1.0))],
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
            let mv_base = p.get("reporting_market_value").and_then(Value::as_f64);
            let w = p
                .get("weight_nav")
                .or_else(|| p.get("weight"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    mv_base
                        .zip(run.nav_reporting.filter(|n| n.abs() > 1e-9))
                        .map(|(v, n)| v / n)
                })
                .unwrap_or(0.0);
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
