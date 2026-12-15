//! Phase 78: Shared deterministic feasible-position-sizing solver across matched scenarios.
//!
//! Answers "What is the smallest change that meets all my limits?" and "What range of
//! trims fits?" strictly from verified pinned run evidence (or engine-verified candidates).
//! Never guesses linearity without verifying single-holding transfer + zero modeled proceeds
//! return + exact additive `by_ticker_total` consistency; never fabricates share counts on a
//! weight-only book; never auto-applies relaxations or places trades.

use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisRunRecord, ComparisonMatrixView, ComparisonThresholdRule, MultiMarketChildPlan,
    MultiMarketTestOffer, PositionSizingPreconditionCheck, PositionSizingRequest,
    PositionSizingResult, SizingCandidatePoint, SizingConstraintBound, SizingInterval,
    SizingMarketEffect, SizingRelaxationSuggestion,
};
use nami_core::portfolio::is_usd_cash_ticker;

use crate::analysis_matrix::{
    convert_amount_via_run_fx, format_money_4dp, format_precise_abs_gap,
    format_threshold_margin_precise, format_threshold_val, run_by_ticker_total, run_nav_in_ccy,
    run_total_pnl, shocks_economically_equal,
};
use crate::analysis_service::{format_money, format_signed_money};

fn clean_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 {
        0.0
    } else {
        v
    }
}

fn snap_increment(val: f64, inc: f64, round_up: bool) -> f64 {
    if !val.is_finite() || !inc.is_finite() || inc <= 0.0 {
        return val;
    }
    let ratio = val / inc;
    let steps = if round_up {
        (ratio - 1e-12).ceil()
    } else {
        (ratio + 1e-12).floor()
    };
    let decimals = increment_decimals(inc);
    let factor = 10_f64.powi(decimals as i32);
    clean_zero(((steps * inc) * factor).round() / factor)
}

fn increment_decimals(inc: f64) -> usize {
    if inc >= 1.0 - 1e-9 {
        0
    } else if inc >= 0.1 - 1e-9 {
        1
    } else if inc >= 0.01 - 1e-9 {
        2
    } else if inc >= 0.001 - 1e-9 {
        3
    } else {
        4
    }
}

pub(crate) fn format_size_display(val: f64, unit: &str, inc: f64, ccy: &str) -> String {
    let dec = increment_decimals(inc).max(2);
    match unit {
        "pct_of_holding" => format!("{val:.dec$}%"),
        "weight_pp" => format!("{val:.dec$} pp"),
        "cash" => format_money(val, ccy),
        "shares" => format!("{val:.0} shares"),
        "lots" => format!("{val:.0} lots"),
        _ => format!("{val:.dec$}%"),
    }
}

fn round_limit_for_pass(raw: f64, is_upper_cap: bool, unit: &str, ccy: &str) -> f64 {
    if unit != "reporting_money" {
        return raw;
    }
    let scale = if ccy.eq_ignore_ascii_case("JPY") {
        1.0
    } else {
        100.0
    };
    if is_upper_cap {
        (raw * scale - 1e-9).ceil() / scale
    } else {
        (raw * scale + 1e-9).floor() / scale
    }
}

#[derive(Debug, Clone)]
struct MarketLinearEvidence {
    col_key: String,
    col_label: String,
    regime: String,
    parent_run_id: String,
    parent_label: String,
    preserved_locks: Vec<String>,
    effective_date: Option<String>,
    base_pnl_pct: f64,
    base_pnl_rep: f64,
    /// Effect at the reference example size `x_ref` (% of original holding).
    ref_delta_pct: f64,
    ref_delta_rep: f64,
    /// Effect per 1.0 unit of canonical `x` (% of original holding).
    slope_pct_per_pct_holding: f64,
    slope_rep_per_pct_holding: f64,
}

#[derive(Debug, Clone)]
struct ResolvedRuleTarget {
    rule: ComparisonThresholdRule,
    eff_threshold: f64,
    target_col_indices: Vec<usize>,
}

/// Find the clean single-holding -> cash transfer row pair in `matrix`, returning:
/// `(alt_row_idx, ticker, proceeds_ticker, w_base, w_alt, ref_size_pct, ref_run, alt_run)`.
#[allow(clippy::type_complexity)]
fn detect_single_holding_transfer<'a>(
    runs: &'a [AnalysisRunRecord],
    matrix: &ComparisonMatrixView,
    requested_ticker: Option<&str>,
    requested_proceeds: Option<&str>,
) -> std::result::Result<
    (
        usize,
        String,
        String,
        f64,
        f64,
        f64,
        &'a AnalysisRunRecord,
        &'a AnalysisRunRecord,
    ),
    (String, Vec<String>),
> {
    let run_map: IndexMap<&str, &AnalysisRunRecord> =
        runs.iter().map(|r| (r.run_id.as_str(), r)).collect();

    let mut row_sample: Vec<Option<&AnalysisRunRecord>> = vec![None; matrix.rows.len()];
    for cell in &matrix.cells {
        if cell.status == "present" && row_sample[cell.row_idx].is_none() {
            if let Some(rid) = cell.run_id.as_deref() {
                row_sample[cell.row_idx] = run_map.get(rid).copied();
            }
        }
    }

    let Some(base_run) = row_sample.first().and_then(|o| *o) else {
        return Err((
            "Reference portfolio row has no accessible run.".to_string(),
            vec!["Reference portfolio run".to_string()],
        ));
    };

    let req_tk_upper = requested_ticker.map(|s| s.trim().to_ascii_uppercase());
    let req_proc_upper = requested_proceeds.map(|s| s.trim().to_ascii_uppercase());

    for (ri, alt_opt) in row_sample
        .iter()
        .enumerate()
        .take(matrix.rows.len())
        .skip(1)
    {
        let Some(alt_run) = *alt_opt else {
            continue;
        };
        let mut keys: Vec<String> = base_run
            .holdings_weights
            .keys()
            .chain(alt_run.holdings_weights.keys())
            .cloned()
            .collect();
        keys.sort();
        keys.dedup();

        let mut changed: Vec<(String, f64, f64, f64)> = Vec::new();
        for k in keys {
            let wb = base_run.holdings_weights.get(&k).copied().unwrap_or(0.0);
            let wa = alt_run.holdings_weights.get(&k).copied().unwrap_or(0.0);
            let dw = wa - wb;
            if dw.abs() > 1e-7 {
                changed.push((k, wb, wa, dw));
            }
        }
        if changed.len() != 2 {
            continue;
        }
        // Identify the non-cash security and the cash proceeds sleeve
        let (sec, cash) = if is_cash_ticker(&changed[0].0) && !is_cash_ticker(&changed[1].0) {
            (&changed[1], &changed[0])
        } else if is_cash_ticker(&changed[1].0) && !is_cash_ticker(&changed[0].0) {
            (&changed[0], &changed[1])
        } else {
            continue;
        };
        if let Some(ref rt) = req_tk_upper {
            if !sec.0.eq_ignore_ascii_case(rt) {
                continue;
            }
        }
        if let Some(ref rp) = req_proc_upper {
            if !cash.0.eq_ignore_ascii_case(rp) {
                continue;
            }
        }
        // Verify exact weight-conserving transfer: Δw_sec + Δw_cash == 0
        if (sec.3 + cash.3).abs() > 1e-6 {
            continue;
        }
        if sec.1 <= 1e-8 {
            continue;
        }
        // Positive magnitude of the change as % of row 0's original holding weight
        let change_mag_pct = ((sec.1 - sec.2).abs() / sec.1) * 100.0;
        if change_mag_pct < 1e-6 {
            continue;
        }
        return Ok((
            ri,
            sec.0.clone(),
            cash.0.clone(),
            sec.1,
            sec.2,
            change_mag_pct,
            base_run,
            alt_run,
        ));
    }

    let missing_desc = match req_tk_upper {
        Some(t) => format!(
            "Pinned comparison pairs varying only '{t}' against a zero-return cash sleeve (found no clean single-holding transfer for '{t}')."
        ),
        None => "Pinned comparison pairs varying a single holding against an explicit cash proceeds sleeve (multiple holdings changed or no cash transfer pair present).".to_string(),
    };
    Err((missing_desc.clone(), vec![missing_desc]))
}

fn is_cash_ticker(tk: &str) -> bool {
    let u = tk.trim().to_ascii_uppercase();
    is_usd_cash_ticker(&u) || u.starts_with("CASH-") || u == "CASH"
}

#[allow(clippy::too_many_arguments)]
fn unsupported_sizing_result(
    ticker: String,
    proceeds: String,
    unit: String,
    inc: f64,
    objective: String,
    ccy: &str,
    lang: &str,
    reasons: Vec<String>,
    missing_inputs: Vec<String>,
    status: &str,
) -> PositionSizingResult {
    let reason_line = reasons.join(" ");
    let headline = if status == "incomplete" {
        if lang == "ja" {
            format!("条件または市場データが不足しているため、実行可能範囲を確定できません。{reason_line}")
        } else {
            format!("Cannot determine a complete feasible size range yet. {reason_line}")
        }
    } else if lang == "ja" {
        format!("固定ケースからの直接サイズ算出は未対応です。{reason_line}")
    } else {
        format!("Feasible position sizing cannot be solved from pinned data alone. {reason_line}")
    };
    let mut md = format!("**{headline}**\n");
    if !missing_inputs.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**不足している入力・前提:**\n"
        } else {
            "\n**Missing inputs / preconditions:**\n"
        });
        for m in &missing_inputs {
            md.push_str(&format!("- {m}\n"));
        }
    }
    PositionSizingResult {
        status: status.to_string(),
        ticker,
        proceeds_ticker: proceeds.clone(),
        size_unit: unit,
        increment: inc,
        objective,
        current_example_size: None,
        current_example_feasible: None,
        continuous_min: None,
        continuous_max: None,
        discrete_min: None,
        discrete_max: None,
        intervals: Vec::new(),
        lower_binding_constraint: None,
        upper_binding_constraint: None,
        all_bounds: Vec::new(),
        recommended_point: None,
        upper_boundary_point: None,
        current_example_point: None,
        selected_preview: None,
        adjacent_excluded: Vec::new(),
        relaxation_suggestions: Vec::new(),
        preconditions: PositionSizingPreconditionCheck {
            passed: false,
            method: "unsupported".to_string(),
            reference_size_pct: None,
            reference_ticker_weight_pct: None,
            alternate_ticker_weight_pct: None,
            proceeds_ticker: Some(proceeds),
            reasons,
            missing_inputs,
        },
        multi_market_test_offer: None,
        headline,
        summary_markdown: md,
        currency: ccy.to_string(),
        verification_basis: "unsupported".to_string(),
        warnings: Vec::new(),
    }
}

/// Compute the exact continuous & discrete feasible position-size interval, binding constraints,
/// independently re-evaluated boundary & adjacent excluded points, relaxation suggestions when
/// infeasible, and a zero-cost multi-market test offer.
pub fn compute_feasible_position_size(
    runs: &[AnalysisRunRecord],
    matrix: &ComparisonMatrixView,
    active_rules: &[ComparisonThresholdRule],
    req: &PositionSizingRequest,
    comparison_id: Option<&str>,
    ccy: &str,
    lang: &str,
) -> PositionSizingResult {
    let unit = if req.size_unit.trim().is_empty() {
        "pct_of_holding".to_string()
    } else {
        req.size_unit.trim().to_ascii_lowercase()
    };
    let inc = req
        .increment
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(match unit.as_str() {
            "cash" => 1.0,
            "shares" | "lots" => 1.0,
            _ => 0.01,
        });
    let objective = if req.objective.trim().is_empty() {
        "smallest_change".to_string()
    } else {
        req.objective.trim().to_ascii_lowercase()
    };

    let enabled_rules: Vec<ComparisonThresholdRule> =
        active_rules.iter().filter(|r| r.enabled).cloned().collect();
    if enabled_rules.is_empty() {
        return unsupported_sizing_result(
            req.ticker
                .clone()
                .unwrap_or_else(|| "Selected holding".to_string()),
            req.proceeds_ticker
                .clone()
                .unwrap_or_else(|| "CASH-USD".to_string()),
            unit,
            inc,
            objective,
            ccy,
            lang,
            vec![if lang == "ja" {
                "サイズ算出には少なくとも1つのユーザー指定条件（下限または上限）が必要です。既定の条件は自動設定しません。"
                    .to_string()
            } else {
                "At least one user-defined limit (floor or cap) is required to solve for a feasible size; Nami never invents default limits."
                    .to_string()
            }],
            vec!["User-defined protection floor and/or upside-cost cap".to_string()],
            "incomplete",
        );
    }

    // 1. Detect clean single-holding -> cash transfer row pair from matrix
    let (
        alt_row_idx,
        ticker,
        proceeds_ticker,
        w_base,
        w_alt,
        ref_size_pct,
        base_sample,
        _alt_sample,
    ) = match detect_single_holding_transfer(
        runs,
        matrix,
        req.ticker.as_deref(),
        req.proceeds_ticker.as_deref(),
    ) {
        Ok(tuple) => tuple,
        Err((reason, missing)) => {
            return unsupported_sizing_result(
                req.ticker.clone().unwrap_or_else(|| "Position".to_string()),
                req.proceeds_ticker
                    .clone()
                    .unwrap_or_else(|| "CASH-USD".to_string()),
                unit,
                inc,
                objective,
                ccy,
                lang,
                vec![reason],
                missing,
                "unsupported",
            );
        }
    };

    // 2. Unit feasibility & weight-only share guard: NEVER fabricate share counts for a weight-only book!
    if !matches!(unit.as_str(), "pct_of_holding" | "weight_pp" | "cash") {
        let has_actual_shares = base_sample.holdings_basis != "hypothetical_weights"
            && base_sample
                .resolved_positions
                .iter()
                .any(|p| p.ticker.eq_ignore_ascii_case(&ticker) && p.quantity > 0.0);
        if !has_actual_shares {
            let reason = if lang == "ja" {
                format!(
                    "この分析はウェイト指定の仮説ポートフォリオ（`{}`）のため、`{ticker}` の実株数・単元サイズを捏造できません。保有比率（%）またはウェイト（pp）・金額ベースで指定するか、実株数ポートフォリオを使用してください。",
                    base_sample.holdings_basis
                )
            } else {
                format!(
                    "Cannot size `{ticker}` in '{unit}' on a weight-only book (`{}`): actual share quantities, lot sizes, and per-share marks are unavailable and are never fabricated.",
                    base_sample.holdings_basis
                )
            };
            return unsupported_sizing_result(
                ticker.clone(),
                proceeds_ticker,
                unit.clone(),
                inc,
                objective,
                ccy,
                lang,
                vec![reason],
                vec![format!(
                    "Actual share count, exchange lot size, and per-share price for {ticker}"
                )],
                "unsupported",
            );
        }
        if !req.allow_new_runs {
            let reason = if lang == "ja" {
                format!(
                    "`{unit}` 単位の離散株数・売買単位・手数料チェックにはエンジン再検証が必要ですが、新規実行が禁止されています。"
                )
            } else {
                format!(
                    "Sizing `{ticker}` in discrete '{unit}' requires engine verification of lot/fee constraints, but new runs are disallowed."
                )
            };
            return unsupported_sizing_result(
                ticker.clone(),
                proceeds_ticker,
                unit.clone(),
                inc,
                objective,
                ccy,
                lang,
                vec![reason],
                vec![format!(
                    "Allow engine verification (allow_new_runs=true) for discrete {unit}"
                )],
                "unsupported",
            );
        }
    }

    // 3. Verify strict additive/linearity preconditions across EVERY present matched market column!
    let run_map: IndexMap<&str, &AnalysisRunRecord> =
        runs.iter().map(|r| (r.run_id.as_str(), r)).collect();
    let mut market_evidence: IndexMap<usize, MarketLinearEvidence> = IndexMap::new();
    let mut precond_reasons: Vec<String> = Vec::new();
    let mut missing_inputs: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut nav_anchor_ccy: Option<f64> = None;

    for (ci, col) in matrix.cols.iter().enumerate() {
        let base_cell = matrix
            .cells
            .iter()
            .find(|c| c.row_idx == 0 && c.col_idx == ci);
        let alt_cell = matrix
            .cells
            .iter()
            .find(|c| c.row_idx == alt_row_idx && c.col_idx == ci);
        let (Some(bc), Some(ac)) = (base_cell, alt_cell) else {
            continue;
        };
        if bc.status != "present" || ac.status != "present" {
            continue;
        }
        let (Some(bid), Some(aid)) = (bc.run_id.as_deref(), ac.run_id.as_deref()) else {
            continue;
        };
        let (Some(br), Some(ar)) = (run_map.get(bid).copied(), run_map.get(aid).copied()) else {
            continue;
        };

        // Check date, horizon, model, NAV, and shock alignment between row 0 and alt row
        if br.effective_pricing_date != ar.effective_pricing_date
            || br.effective_fx_date != ar.effective_fx_date
            || br.effective_factor_date != ar.effective_factor_date
        {
            precond_reasons.push(format!(
                "Market '{}': pricing/FX/factor dates differ between full and alternate runs.",
                col.label
            ));
            missing_inputs.push(format!("Date-aligned runs for market '{}'", col.label));
            continue;
        }
        if br.horizon_label != ar.horizon_label || br.model_version != ar.model_version {
            precond_reasons.push(format!(
                "Market '{}': horizon or model version differs between full and alternate runs.",
                col.label
            ));
            continue;
        }
        if !shocks_economically_equal(&br.factor_shocks, &ar.factor_shocks) {
            precond_reasons.push(format!(
                "Market '{}': factor shock vectors are not identical between paired runs.",
                col.label
            ));
            continue;
        }
        let (Some(bp), Some(ap)) = (run_total_pnl(br), run_total_pnl(ar)) else {
            precond_reasons.push(format!(
                "Market '{}': modeled P&L is unavailable.",
                col.label
            ));
            continue;
        };
        let (Some(bn), Some(an)) = (run_nav_in_ccy(br, ccy), run_nav_in_ccy(ar, ccy)) else {
            precond_reasons.push(format!(
                "Market '{}': pinned NAV in {ccy} is unavailable.",
                col.label
            ));
            missing_inputs.push(format!("Pinned NAV and FX conversion to {ccy}"));
            continue;
        };
        if (bn - an).abs() > 1e-4_f64.max(bn.abs() * 1e-6) {
            precond_reasons.push(format!(
                "Market '{}': NAV differs between full ({}) and alternate ({}) runs.",
                col.label,
                format_money(bn, ccy),
                format_money(an, ccy)
            ));
            continue;
        }
        if let Some(prev_nav) = nav_anchor_ccy {
            if (prev_nav - bn).abs() > 1e-4_f64.max(prev_nav.abs() * 1e-6) {
                warnings.push(format!(
                    "Pinned NAV differs slightly across markets ({} vs {}).",
                    format_money(prev_nav, ccy),
                    format_money(bn, ccy)
                ));
            }
        } else {
            nav_anchor_ccy = Some(bn);
        }

        // Verify zero modeled return on proceeds cash sleeve & exact additive ticker scaling!
        let by_b = run_by_ticker_total(br);
        let by_a = run_by_ticker_total(ar);
        let cash_contrib_a = by_a.get(&proceeds_ticker).copied().unwrap_or(0.0);
        let cash_contrib_b = by_b.get(&proceeds_ticker).copied().unwrap_or(0.0);
        if cash_contrib_a.abs() > 1e-8 || cash_contrib_b.abs() > 1e-8 {
            precond_reasons.push(format!(
                "Market '{}': proceeds sleeve `{}` has non-zero modeled contribution ({:+.6}%), so scaling is not purely additive without FX/cash modeling.",
                col.label,
                proceeds_ticker,
                cash_contrib_a * 100.0
            ));
            missing_inputs.push(format!(
                "Engine-verified repricing for cash/FX proceeds `{proceeds_ticker}`"
            ));
            continue;
        }
        let obs_delta_pct = ap - bp;
        if let Some(&tk_contrib_base) = by_b.get(&ticker) {
            let expected_additive_delta = ((w_alt - w_base) / w_base) * tk_contrib_base;
            if (obs_delta_pct - expected_additive_delta).abs() > 1e-5 {
                precond_reasons.push(format!(
                    "Market '{}': observed P&L change ({:+.6}%) deviates from additive fixed-contribution scaling ({:+.6}%), indicating nonlinear or non-additive effects.",
                    col.label,
                    obs_delta_pct * 100.0,
                    expected_additive_delta * 100.0
                ));
                missing_inputs.push(
                    "Engine-verified candidate runs (allow_new_runs=true) for nonlinear response"
                        .to_string(),
                );
                continue;
            }
        } else {
            precond_reasons.push(format!(
                "Market '{}': `by_ticker_total[{ticker}]` missing; cannot verify additive linearity from two observations alone.",
                col.label
            ));
            missing_inputs.push(format!(
                "Per-holding attribution `by_ticker_total[{ticker}]`"
            ));
            continue;
        }

        // Verify unchanged holdings had unchanged contributions
        for (other_tk, &c_b) in &by_b {
            if other_tk == &ticker || other_tk == &proceeds_ticker {
                continue;
            }
            let c_a = by_a.get(other_tk).copied().unwrap_or(0.0);
            if (c_a - c_b).abs() > 1e-5 {
                precond_reasons.push(format!(
                    "Market '{}': unchanged holding `{other_tk}` shifted contribution ({:+.6}% → {:+.6}%), violating fixed-contribution additivity.",
                    col.label,
                    c_b * 100.0,
                    c_a * 100.0
                ));
                missing_inputs.push("Engine-verified repricing (non-additive book)".to_string());
                break;
            }
        }
        if !precond_reasons.is_empty() {
            continue;
        }

        let base_pnl_rep = bp * bn;
        let alt_pnl_rep = ap * an;
        let ref_delta_rep = alt_pnl_rep - base_pnl_rep;
        let regime = matrix
            .portfolio_effects_by_col
            .iter()
            .find(|e| e.row_idx == Some(alt_row_idx) && e.col_idx == Some(ci))
            .and_then(|e| e.market_regime.clone())
            .unwrap_or_else(|| {
                if bp < -1e-9 && ap < -1e-9 {
                    "loss".to_string()
                } else if bp > 1e-9 && ap > 1e-9 {
                    "gain".to_string()
                } else {
                    "unknown".to_string()
                }
            });

        market_evidence.insert(
            ci,
            MarketLinearEvidence {
                col_key: col.key.clone(),
                col_label: col.label.clone(),
                regime,
                parent_run_id: br.run_id.clone(),
                parent_label: bc
                    .distinguishable_label
                    .clone()
                    .unwrap_or_else(|| br.branch_label.clone()),
                preserved_locks: br.locked_factors.clone(),
                effective_date: br
                    .effective_pricing_date
                    .clone()
                    .or_else(|| br.requested_as_of_date.clone()),
                base_pnl_pct: bp,
                base_pnl_rep,
                ref_delta_pct: obs_delta_pct,
                ref_delta_rep,
                slope_pct_per_pct_holding: obs_delta_pct / ref_size_pct,
                slope_rep_per_pct_holding: ref_delta_rep / ref_size_pct,
            },
        );
    }

    if !precond_reasons.is_empty() || market_evidence.is_empty() {
        if precond_reasons.is_empty() {
            precond_reasons.push(
                "No complete matched market pairs were available to verify linear scaling."
                    .to_string(),
            );
        }
        return unsupported_sizing_result(
            ticker,
            proceeds_ticker,
            unit,
            inc,
            objective,
            ccy,
            lang,
            precond_reasons,
            missing_inputs,
            "unsupported",
        );
    }

    // Conversion scale from canonical `x` (% of original holding, 0..=100) to requested `unit`:
    //   - pct_of_holding: 1.0
    //   - weight_pp:      w_base (e.g. 10% of 30% holding = 3.0 pp)
    //   - cash:           (w_base * nav_ccy) / 100.0 (e.g. 10% of S$30,000 = S$3,000)
    let nav_ccy_val = nav_anchor_ccy.unwrap_or(100_000.0);
    let unit_per_pct_holding = match unit.as_str() {
        "weight_pp" => w_base,
        "cash" => (w_base * nav_ccy_val) / 100.0,
        _ => 1.0,
    };
    if !unit_per_pct_holding.is_finite() || unit_per_pct_holding <= 0.0 {
        return unsupported_sizing_result(
            ticker,
            proceeds_ticker,
            unit,
            inc,
            objective,
            ccy,
            lang,
            vec![
                "Zero base position weight or NAV cannot be converted to sizing units.".to_string(),
            ],
            vec!["Positive base position weight and pinned NAV".to_string()],
            "unsupported",
        );
    }

    // Physical inventory domain in canonical `x` (% of row 0's original holding, strictly >= 0):
    // For a trim (`w_base >= w_alt`), `0 <= x <= 100` (cannot trim more than 100% of original holding).
    // For an add (`w_base < w_alt`), bounded by available cash proceeds sleeve (`base_cash / w_base * 100`).
    let is_trim = w_base >= w_alt;
    let base_cash_w = base_sample
        .holdings_weights
        .get(&proceeds_ticker)
        .copied()
        .unwrap_or(0.0);
    let max_inventory_x = if is_trim {
        100.0
    } else if w_base > 1e-8 {
        ((base_cash_w / w_base) * 100.0).max(ref_size_pct)
    } else {
        100.0
    };
    let phys_lo_x = req
        .min_bound
        .map(|b| (b / unit_per_pct_holding).max(0.0))
        .unwrap_or(0.0);
    let phys_hi_x = req
        .max_bound
        .map(|b| (b / unit_per_pct_holding).min(max_inventory_x))
        .unwrap_or(max_inventory_x);

    // 4. Resolve each active rule's target markets & check for missing markets
    let mut resolved_rules: Vec<ResolvedRuleTarget> = Vec::new();
    let mut has_missing_required_market = false;
    let mut missing_market_reasons: Vec<String> = Vec::new();

    for rule in &enabled_rules {
        let eff_threshold = if rule.unit == "reporting_money" {
            let orig_ccy = rule.currency.as_deref().unwrap_or(ccy);
            match convert_amount_via_run_fx(base_sample, rule.threshold_value, orig_ccy, ccy) {
                Some(v) => v,
                None => {
                    return unsupported_sizing_result(
                        ticker,
                        proceeds_ticker,
                        unit,
                        inc,
                        objective,
                        ccy,
                        lang,
                        vec![format!(
                            "Pinned FX conversion from {orig_ccy} to {ccy} is unavailable for rule '{}'.",
                            rule.label
                        )],
                        vec![format!("Pinned FX rate {orig_ccy}/{ccy}")],
                        "incomplete",
                    );
                }
            }
        } else {
            rule.threshold_value
        };

        let mut target_cols: Vec<usize> = Vec::new();
        for ck in &rule.market_col_keys {
            if let Some(ci) = matrix.cols.iter().position(|c| &c.key == ck) {
                if !target_cols.contains(&ci) {
                    target_cols.push(ci);
                }
            }
        }
        for rid in &rule.market_run_ids {
            for cell in &matrix.cells {
                if cell.run_id.as_deref() == Some(rid.as_str())
                    && !target_cols.contains(&cell.col_idx)
                {
                    target_cols.push(cell.col_idx);
                }
            }
        }
        if target_cols.is_empty() {
            let role = rule.market_role.as_deref().unwrap_or("");
            if rule.kind == "max_regret" || role == "all" {
                target_cols = (0..matrix.cols.len()).collect();
            } else {
                for (ci, _col) in matrix.cols.iter().enumerate() {
                    let col_sign = matrix
                        .cells
                        .iter()
                        .filter(|c| c.col_idx == ci && c.status == "present")
                        .filter_map(|c| c.pnl_pct)
                        .fold(0i8, |acc, p| {
                            if p < -1e-9 {
                                if acc <= 0 {
                                    -1
                                } else {
                                    acc
                                }
                            } else if p > 1e-9 {
                                if acc >= 0 {
                                    1
                                } else {
                                    acc
                                }
                            } else {
                                acc
                            }
                        });
                    let matches = match role {
                        "selloff" | "downturn" | "loss" => col_sign < 0,
                        "rebound" | "rally" | "upside" | "gain" => col_sign > 0,
                        _ => false,
                    };
                    if matches {
                        target_cols.push(ci);
                    }
                }
            }
        }

        let mut present_cols = Vec::new();
        if target_cols.is_empty() {
            has_missing_required_market = true;
            let msg = format!(
                "No market matching rule '{}' is present in the selected cases.",
                rule.label
            );
            missing_market_reasons.push(msg);
        } else {
            for ci in target_cols {
                if market_evidence.contains_key(&ci) {
                    present_cols.push(ci);
                } else {
                    has_missing_required_market = true;
                    let lbl = matrix
                        .cols
                        .get(ci)
                        .map(|c| c.label.clone())
                        .unwrap_or_else(|| format!("Market {}", ci + 1));
                    missing_market_reasons.push(format!(
                        "Missing or conflicting case under '{lbl}' required by rule '{}'.",
                        rule.label
                    ));
                }
            }
        }

        resolved_rules.push(ResolvedRuleTarget {
            rule: rule.clone(),
            eff_threshold,
            target_col_indices: present_cols,
        });
    }

    // 5. Derive every individual linear bound in canonical `x` (% of original holding)
    let mut all_bounds: Vec<SizingConstraintBound> = Vec::new();
    let mut cont_lo_x = phys_lo_x;
    let mut cont_hi_x = phys_hi_x;
    let mut unconditionally_infeasible = phys_lo_x > phys_hi_x + 1e-12;

    for rt in &resolved_rules {
        for &ci in &rt.target_col_indices {
            let ev = &market_evidence[&ci];
            let slope = match rt.rule.unit.as_str() {
                "reporting_money" => ev.slope_rep_per_pct_holding,
                "pct_points" => ev.slope_pct_per_pct_holding * 100.0,
                _ => ev.slope_pct_per_pct_holding,
            };
            let base_val = match rt.rule.unit.as_str() {
                "reporting_money" => ev.base_pnl_rep,
                "pct_points" => ev.base_pnl_pct * 100.0,
                _ => ev.base_pnl_pct,
            };
            let thr = rt.eff_threshold;

            let (side, bound_x, eq) = match rt.rule.kind.as_str() {
                "min_savings" | "min_delta_vs_baseline" => {
                    if slope > 1e-12 {
                        let req_x = thr / slope;
                        let eq_str = format!(
                            "{} × (x / {:.2}%) >= {}  ⇒  x >= {:.6}%",
                            format_signed_money_or_unit(
                                ev.ref_delta_rep,
                                ev.ref_delta_pct,
                                &rt.rule.unit,
                                ccy
                            ),
                            ref_size_pct,
                            format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                            req_x
                        );
                        ("lower", Some(req_x), eq_str)
                    } else if slope < -1e-12 {
                        // Negative slope: `slope * x >= thr` -> `x <= thr / slope`
                        let req_x = thr / slope;
                        if req_x < phys_lo_x - 1e-12 {
                            (
                                "infeasible",
                                None,
                                format!(
                                    "Negative effect ({}) cannot achieve min savings {}",
                                    format_signed_money_or_unit(
                                        ev.ref_delta_rep,
                                        ev.ref_delta_pct,
                                        &rt.rule.unit,
                                        ccy
                                    ),
                                    format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                ),
                            )
                        } else {
                            (
                                "upper",
                                Some(req_x),
                                format!(
                                    "{} × (x / {:.2}%) >= {}  ⇒  x <= {:.6}%",
                                    format_signed_money_or_unit(
                                        ev.ref_delta_rep,
                                        ev.ref_delta_pct,
                                        &rt.rule.unit,
                                        ccy
                                    ),
                                    ref_size_pct,
                                    format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                    req_x
                                ),
                            )
                        }
                    } else if 0.0 + 1e-9 >= thr {
                        (
                            "unconstrained",
                            None,
                            format!(
                                "Zero effect under {} satisfies floor {}",
                                ev.col_label,
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                            ),
                        )
                    } else {
                        (
                            "infeasible",
                            None,
                            format!(
                                "Zero modeled effect under {} cannot reach positive floor {}",
                                ev.col_label,
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                            ),
                        )
                    }
                }
                "max_upside_cost" | "max_drag_vs_baseline" | "max_regret" => {
                    // Upside cost / regret vs full book = max(-slope * x, 0) <= thr
                    if slope >= -1e-12 {
                        (
                            "unconstrained",
                            None,
                            format!(
                                "No upside cost under {} ({} >= 0), satisfies cap {}",
                                ev.col_label,
                                format_signed_money_or_unit(
                                    ev.ref_delta_rep,
                                    ev.ref_delta_pct,
                                    &rt.rule.unit,
                                    ccy
                                ),
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                            ),
                        )
                    } else {
                        let cost_rate = -slope;
                        let max_x = (thr / cost_rate).max(0.0);
                        let eq_str = format!(
                            "{} × (x / {:.2}%) <= {}  ⇒  x <= {:.6}%",
                            format_threshold_val(
                                Some(match rt.rule.unit.as_str() {
                                    "reporting_money" => (-ev.ref_delta_rep).max(0.0),
                                    "pct_points" => (-ev.ref_delta_pct * 100.0).max(0.0),
                                    _ => (-ev.ref_delta_pct).max(0.0),
                                }),
                                &rt.rule.unit,
                                ccy
                            ),
                            ref_size_pct,
                            format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                            max_x
                        );
                        ("upper", Some(max_x), eq_str)
                    }
                }
                "min_absolute_pnl" => {
                    let needed = thr - base_val;
                    if slope > 1e-12 {
                        let req_x = needed / slope;
                        (
                            "lower",
                            Some(req_x),
                            format!(
                                "base + slope × x >= {}  ⇒  x >= {:.6}%",
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                req_x
                            ),
                        )
                    } else if slope < -1e-12 {
                        let max_x = needed / slope;
                        (
                            "upper",
                            Some(max_x),
                            format!(
                                "base + slope × x >= {}  ⇒  x <= {:.6}%",
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                max_x
                            ),
                        )
                    } else if base_val + 1e-9 >= thr {
                        (
                            "unconstrained",
                            None,
                            "Base P&L already satisfies floor".to_string(),
                        )
                    } else {
                        (
                            "infeasible",
                            None,
                            "Zero slope cannot raise P&L to floor".to_string(),
                        )
                    }
                }
                _ => ("unconstrained", None, "Unsupported rule kind".to_string()),
            };

            match side {
                "lower" => {
                    if let Some(bx) = bound_x {
                        if bx > cont_lo_x {
                            cont_lo_x = bx;
                        }
                    }
                }
                "upper" => {
                    if let Some(bx) = bound_x {
                        if bx < cont_hi_x {
                            cont_hi_x = bx;
                        }
                    }
                }
                "infeasible" => {
                    unconditionally_infeasible = true;
                }
                _ => {}
            }

            let cont_u = bound_x.map(|bx| bx * unit_per_pct_holding);
            let disc_u = match (side, cont_u) {
                ("lower", Some(cu)) => Some(snap_increment(cu.max(0.0), inc, true)),
                ("upper", Some(cu)) => Some(snap_increment(cu.max(0.0), inc, false)),
                _ => None,
            };

            all_bounds.push(SizingConstraintBound {
                rule_id: rt.rule.rule_id.clone(),
                rule_label: rt.rule.label.clone(),
                market_col_key: ev.col_key.clone(),
                market_label: ev.col_label.clone(),
                kind: rt.rule.kind.clone(),
                bound_side: side.to_string(),
                continuous_size: cont_u,
                discrete_size: disc_u,
                is_binding: false,
                equation: eq,
            });
        }
    }

    // Mark binding lower & upper constraints (including genuine ties!)
    let cont_lo_u = cont_lo_x * unit_per_pct_holding;
    let cont_hi_u = cont_hi_x * unit_per_pct_holding;
    let max_lower_bound_u = all_bounds
        .iter()
        .filter(|b| b.bound_side == "lower")
        .filter_map(|b| b.continuous_size)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_upper_bound_u = all_bounds
        .iter()
        .filter(|b| b.bound_side == "upper")
        .filter_map(|b| b.continuous_size)
        .fold(f64::INFINITY, f64::min);

    for b in &mut all_bounds {
        if b.bound_side == "lower" {
            if let Some(cs) = b.continuous_size {
                if (cs - max_lower_bound_u).abs() <= 1e-9
                    && cs >= phys_lo_x * unit_per_pct_holding - 1e-9
                {
                    b.is_binding = true;
                }
            }
        } else if b.bound_side == "upper" {
            if let Some(cs) = b.continuous_size {
                if (cs - min_upper_bound_u).abs() <= 1e-9
                    && cs <= phys_hi_x * unit_per_pct_holding + 1e-9
                {
                    b.is_binding = true;
                }
            }
        }
    }

    let lower_binding_constraint = all_bounds
        .iter()
        .find(|b| b.bound_side == "lower" && b.is_binding)
        .cloned();
    let upper_binding_constraint = all_bounds
        .iter()
        .find(|b| b.bound_side == "upper" && b.is_binding)
        .cloned();

    // Helper: independently evaluate ANY candidate size `size_u` in requested `unit` at full precision!
    let eval_candidate = |size_u: f64, label: String| -> SizingCandidatePoint {
        let x_pct = size_u / unit_per_pct_holding;
        let signed_shift = if is_trim { -1.0 } else { 1.0 };
        let new_tk_w = (w_base * (1.0 + signed_shift * x_pct / 100.0)).max(0.0);
        let new_cash_w = (base_cash_w - (new_tk_w - w_base)).max(0.0);

        let mut failed_reasons: Vec<String> = Vec::new();
        if x_pct < phys_lo_x - 1e-9 || x_pct > phys_hi_x + 1e-9 {
            failed_reasons.push(format!(
                "Size {} is outside physical/permitted bounds [{:.2}%, {:.2}%].",
                format_size_display(size_u, &unit, inc, ccy),
                phys_lo_x,
                phys_hi_x
            ));
        }

        // Track per-market check status & worst margin
        let mut col_status: IndexMap<usize, (&'static str, Option<f64>, Option<String>)> =
            IndexMap::new();
        for rt in &resolved_rules {
            for &ci in &rt.target_col_indices {
                let ev = &market_evidence[&ci];
                let d_rep = clean_zero(ev.slope_rep_per_pct_holding * x_pct);
                let d_pct = clean_zero(ev.slope_pct_per_pct_holding * x_pct);
                let val_in_rule_unit = match rt.rule.unit.as_str() {
                    "reporting_money" => d_rep,
                    "pct_points" => d_pct * 100.0,
                    _ => d_pct,
                };
                let (pass, margin) = match rt.rule.kind.as_str() {
                    "min_savings" | "min_delta_vs_baseline" => {
                        let m = clean_zero(val_in_rule_unit - rt.eff_threshold);
                        (val_in_rule_unit + 1e-9 >= rt.eff_threshold, m)
                    }
                    "max_upside_cost" | "max_drag_vs_baseline" | "max_regret" => {
                        let cost = clean_zero((-val_in_rule_unit).max(0.0));
                        let m = clean_zero(rt.eff_threshold - cost);
                        (cost <= rt.eff_threshold + 1e-9, m)
                    }
                    "min_absolute_pnl" => {
                        let base_v = match rt.rule.unit.as_str() {
                            "reporting_money" => ev.base_pnl_rep,
                            "pct_points" => ev.base_pnl_pct * 100.0,
                            _ => ev.base_pnl_pct,
                        };
                        let abs_v = base_v + val_in_rule_unit;
                        let m = clean_zero(abs_v - rt.eff_threshold);
                        (abs_v + 1e-9 >= rt.eff_threshold, m)
                    }
                    _ => (true, 0.0),
                };
                let m_disp =
                    format_threshold_margin_precise(Some(margin), &rt.rule.unit, ccy, lang);
                if !pass {
                    let gap = format_precise_abs_gap(margin.abs(), &rt.rule.unit, ccy, lang);
                    let obs = match rt.rule.kind.as_str() {
                        "max_upside_cost" | "max_drag_vs_baseline" | "max_regret" => {
                            format_threshold_val(
                                Some((-val_in_rule_unit).max(0.0)),
                                &rt.rule.unit,
                                ccy,
                            )
                        }
                        _ => format_threshold_val(Some(val_in_rule_unit), &rt.rule.unit, ccy),
                    };
                    let lim = format_threshold_val(Some(rt.eff_threshold), &rt.rule.unit, ccy);
                    failed_reasons.push(if lang == "ja" {
                        format!(
                            "{}: 実測 {obs}（条件 {lim} に対して {gap} 不適合）",
                            ev.col_label
                        )
                    } else {
                        format!("{}: {obs} vs limit {lim} (missed by {gap})", ev.col_label)
                    });
                }
                let entry =
                    col_status
                        .entry(ci)
                        .or_insert(("pass", Some(margin), Some(m_disp.clone())));
                if !pass {
                    *entry = ("fail", Some(margin), Some(m_disp));
                }
            }
        }

        let mut per_market_effects = Vec::with_capacity(market_evidence.len());
        for (&ci, ev) in &market_evidence {
            let d_rep = clean_zero(ev.slope_rep_per_pct_holding * x_pct);
            let d_pct = clean_zero(ev.slope_pct_per_pct_holding * x_pct);
            let (st, m_val, m_disp) = col_status
                .get(&ci)
                .cloned()
                .map(|(s, m, md)| (Some(s.to_string()), m, md))
                .unwrap_or((None, None, None));
            per_market_effects.push(SizingMarketEffect {
                market_col_key: ev.col_key.clone(),
                market_label: ev.col_label.clone(),
                market_regime: ev.regime.clone(),
                reference_pnl_reporting: Some(ev.base_pnl_rep),
                projected_pnl_reporting: Some(ev.base_pnl_rep + d_rep),
                delta_reporting: Some(d_rep),
                delta_pct: Some(d_pct),
                delta_display: format_signed_money(d_rep, ccy),
                baseline_example_delta_reporting: Some(ev.ref_delta_rep),
                baseline_example_delta_display: Some(format_signed_money(ev.ref_delta_rep, ccy)),
                rule_status: st,
                margin_reporting: m_val,
                margin_display: m_disp,
            });
        }

        SizingCandidatePoint {
            size_value: size_u,
            size_unit: unit.clone(),
            size_display: format_size_display(size_u, &unit, inc, ccy),
            label,
            feasible: failed_reasons.is_empty() && !has_missing_required_market,
            new_ticker_weight_pct: clean_zero(new_tk_w * 100.0),
            new_proceeds_weight_pct: clean_zero(new_cash_w * 100.0),
            per_market_effects,
            failed_reasons,
            verification_basis: "pinned_additive_verified".to_string(),
        }
    };

    // 6. Compute discrete boundaries (`ceil` for lower, `floor` for upper) and re-evaluate!
    let cont_feasible = !unconditionally_infeasible && cont_lo_x <= cont_hi_x + 1e-12;
    let mut disc_lo_u = if cont_feasible {
        Some(snap_increment(
            cont_lo_u.max(phys_lo_x * unit_per_pct_holding),
            inc,
            true,
        ))
    } else {
        None
    };
    let mut disc_hi_u = if cont_feasible {
        Some(snap_increment(
            cont_hi_u.min(phys_hi_x * unit_per_pct_holding),
            inc,
            false,
        ))
    } else {
        None
    };

    // Defensive inward verification on discrete endpoints (re-evaluate at full precision!)
    if let (Some(mut lo), Some(mut hi)) = (disc_lo_u, disc_hi_u) {
        if !has_missing_required_market {
            while lo <= hi + 1e-12 && !eval_candidate(lo, "lower_check".to_string()).feasible {
                lo = snap_increment(lo + inc, inc, true);
            }
            while hi >= lo - 1e-12 && !eval_candidate(hi, "upper_check".to_string()).feasible {
                hi = snap_increment(hi - inc, inc, false);
            }
        }
        if lo <= hi + 1e-12 {
            disc_lo_u = Some(lo);
            disc_hi_u = Some(hi);
        } else {
            disc_lo_u = None;
            disc_hi_u = None;
        }
    }

    let is_discrete_feasible =
        cont_feasible && disc_lo_u.is_some() && disc_hi_u.is_some() && !has_missing_required_market;

    let status = if has_missing_required_market {
        if !cont_feasible {
            "infeasible"
        } else {
            "incomplete"
        }
    } else if is_discrete_feasible {
        "feasible"
    } else {
        "infeasible"
    };

    let current_example_u = ref_size_pct * unit_per_pct_holding;
    let current_example_point = eval_candidate(
        current_example_u,
        if lang == "ja" {
            "現在の比較例".to_string()
        } else {
            "Current example".to_string()
        },
    );
    let current_example_feasible = Some(current_example_point.feasible);

    // Choose recommended point strictly per user's stated objective (never silently switch objective!)
    let recommended_point = if is_discrete_feasible {
        let chosen_u = match objective.as_str() {
            "largest_change" | "max_selloff_protection" => disc_hi_u.unwrap_or(0.0),
            _ => disc_lo_u.unwrap_or(0.0), // smallest_change / min_rebound_cost / feasible_range
        };
        let lbl = match (objective.as_str(), lang == "ja") {
            ("largest_change" | "max_selloff_protection", true) => "最大適合サイズ",
            ("largest_change" | "max_selloff_protection", false) => "Largest feasible trim",
            (_, true) => "最小適合サイズ",
            (_, false) => "Smallest feasible trim",
        };
        Some(eval_candidate(chosen_u, lbl.to_string()))
    } else {
        None
    };

    let upper_boundary_point = if is_discrete_feasible {
        disc_hi_u.map(|hi| {
            eval_candidate(
                hi,
                if lang == "ja" {
                    "実行可能上限".to_string()
                } else {
                    "Upper feasible edge".to_string()
                },
            )
        })
    } else {
        None
    };

    let selected_preview = req.preview_size.filter(|v| v.is_finite()).map(|pv| {
        eval_candidate(
            pv,
            if lang == "ja" {
                format!("プレビュー（{}）", format_size_display(pv, &unit, inc, ccy))
            } else {
                format!("Preview ({})", format_size_display(pv, &unit, inc, ccy))
            },
        )
    });

    // Adjacent excluded boundary checks (`disc_lo - inc` and `disc_hi + inc`)
    let mut adjacent_excluded = Vec::new();
    if let Some(lo) = disc_lo_u {
        let below = snap_increment(lo - inc, inc, false);
        if below >= phys_lo_x * unit_per_pct_holding - 1e-12 {
            let pt = eval_candidate(
                below,
                if lang == "ja" {
                    format!(
                        "下限直下の不適合サイズ（{}）",
                        format_size_display(below, &unit, inc, ccy)
                    )
                } else {
                    format!(
                        "Adjacent excluded below ({})",
                        format_size_display(below, &unit, inc, ccy)
                    )
                },
            );
            if !pt.feasible {
                adjacent_excluded.push(pt);
            }
        }
    }
    if let Some(hi) = disc_hi_u {
        let above = snap_increment(hi + inc, inc, true);
        if above <= phys_hi_x * unit_per_pct_holding + 1e-12 {
            let pt = eval_candidate(
                above,
                if lang == "ja" {
                    format!(
                        "上限直上の不適合サイズ（{}）",
                        format_size_display(above, &unit, inc, ccy)
                    )
                } else {
                    format!(
                        "Adjacent excluded above ({})",
                        format_size_display(above, &unit, inc, ccy)
                    )
                },
            );
            if !pt.feasible {
                adjacent_excluded.push(pt);
            }
        }
    }

    // 7. When INFEASIBLE, compute smallest single-limit relaxation suggestions (holding other limit fixed,
    //    re-evaluated at the requested discrete increment; NEVER auto-applied!).
    let mut relaxation_suggestions: Vec<SizingRelaxationSuggestion> = Vec::new();
    if status == "infeasible" && !unconditionally_infeasible {
        // Suggestion 1: Keep binding lower bound (e.g. sell-off floor) fixed -> snap up to `x_lo_disc`,
        // compute exact required relaxation of each violated upper-bound rule at `x_lo_disc`!
        let lo_disc_u = snap_increment(cont_lo_u.max(phys_lo_x * unit_per_pct_holding), inc, true);
        let lo_disc_x = lo_disc_u / unit_per_pct_holding;
        if lo_disc_x <= phys_hi_x + 1e-12 {
            for rt in &resolved_rules {
                if !matches!(
                    rt.rule.kind.as_str(),
                    "max_upside_cost" | "max_drag_vs_baseline" | "max_regret"
                ) {
                    continue;
                }
                let mut worst_cost: Option<(f64, String)> = None;
                for &ci in &rt.target_col_indices {
                    let ev = &market_evidence[&ci];
                    let slope = match rt.rule.unit.as_str() {
                        "reporting_money" => ev.slope_rep_per_pct_holding,
                        "pct_points" => ev.slope_pct_per_pct_holding * 100.0,
                        _ => ev.slope_pct_per_pct_holding,
                    };
                    let cost = (-slope * lo_disc_x).max(0.0);
                    if cost > rt.eff_threshold + 1e-9
                        && worst_cost.as_ref().map(|(c, _)| cost > *c).unwrap_or(true)
                    {
                        worst_cost = Some((cost, ev.col_label.clone()));
                    }
                }
                if let Some((needed_raw, mkt_lbl)) = worst_cost {
                    let suggested_val = round_limit_for_pass(needed_raw, true, &rt.rule.unit, ccy);
                    let delta_val = clean_zero(suggested_val - rt.eff_threshold);
                    let sz_disp = format_size_display(lo_disc_u, &unit, inc, ccy);
                    let cur_disp = format_threshold_val(Some(rt.eff_threshold), &rt.rule.unit, ccy);
                    let sug_disp = format_threshold_val(Some(suggested_val), &rt.rule.unit, ccy);
                    let del_disp =
                        format_threshold_margin_precise(Some(delta_val), &rt.rule.unit, ccy, lang);
                    let exact_note = if rt.rule.unit == "reporting_money" {
                        format_money_4dp(needed_raw, ccy)
                    } else {
                        format!("{needed_raw:.4}")
                    };
                    relaxation_suggestions.push(SizingRelaxationSuggestion {
                        rule_id: rt.rule.rule_id.clone(),
                        rule_label: rt.rule.label.clone(),
                        market_label: mkt_lbl.clone(),
                        current_limit_value: rt.eff_threshold,
                        current_limit_display: cur_disp.clone(),
                        suggested_limit_value: suggested_val,
                        suggested_limit_display: sug_disp.clone(),
                        delta_value: delta_val,
                        delta_display: del_disp.clone(),
                        resulting_size_value: lo_disc_u,
                        resulting_size_display: sz_disp.clone(),
                        explanation: if lang == "ja" {
                            format!(
                                "下落時の条件を維持する場合、{sz_disp} で反発時の上限を {cur_disp} から {sug_disp} 以上（{del_disp}、実測 {exact_note}）へ引き上げると適合します（自動適用していません）。"
                            )
                        } else {
                            format!(
                                "Holding the protection floor fixed, raising '{}' from {cur_disp} to at least {sug_disp} ({del_disp}; exact {exact_note} at {sz_disp}) restores feasibility at {sz_disp} (not applied automatically).",
                                rt.rule.label
                            )
                        },
                    });
                }
            }
        }

        // Suggestion 2: Keep binding upper bound (e.g. rebound cap) fixed -> snap down to `x_hi_disc`,
        // compute exact required relaxation of each violated lower-bound rule at `x_hi_disc`!
        let hi_disc_u = snap_increment(cont_hi_u.min(phys_hi_x * unit_per_pct_holding), inc, false);
        let hi_disc_x = hi_disc_u / unit_per_pct_holding;
        if hi_disc_x >= phys_lo_x - 1e-12 {
            for rt in &resolved_rules {
                if !matches!(
                    rt.rule.kind.as_str(),
                    "min_savings" | "min_delta_vs_baseline"
                ) {
                    continue;
                }
                let mut weakest_saving: Option<(f64, String)> = None;
                for &ci in &rt.target_col_indices {
                    let ev = &market_evidence[&ci];
                    let slope = match rt.rule.unit.as_str() {
                        "reporting_money" => ev.slope_rep_per_pct_holding,
                        "pct_points" => ev.slope_pct_per_pct_holding * 100.0,
                        _ => ev.slope_pct_per_pct_holding,
                    };
                    let sav = slope * hi_disc_x;
                    if sav + 1e-9 < rt.eff_threshold
                        && weakest_saving
                            .as_ref()
                            .map(|(s, _)| sav < *s)
                            .unwrap_or(true)
                    {
                        weakest_saving = Some((sav, ev.col_label.clone()));
                    }
                }
                if let Some((achievable_raw, mkt_lbl)) = weakest_saving {
                    if achievable_raw >= 0.0 {
                        let suggested_val =
                            round_limit_for_pass(achievable_raw, false, &rt.rule.unit, ccy)
                                .max(0.0);
                        let delta_val = clean_zero(suggested_val - rt.eff_threshold);
                        let sz_disp = format_size_display(hi_disc_u, &unit, inc, ccy);
                        let cur_disp =
                            format_threshold_val(Some(rt.eff_threshold), &rt.rule.unit, ccy);
                        let sug_disp =
                            format_threshold_val(Some(suggested_val), &rt.rule.unit, ccy);
                        let del_disp = format_threshold_margin_precise(
                            Some(delta_val),
                            &rt.rule.unit,
                            ccy,
                            lang,
                        );
                        let exact_note = if rt.rule.unit == "reporting_money" {
                            format_money_4dp(achievable_raw, ccy)
                        } else {
                            format!("{achievable_raw:.4}")
                        };
                        relaxation_suggestions.push(SizingRelaxationSuggestion {
                            rule_id: rt.rule.rule_id.clone(),
                            rule_label: rt.rule.label.clone(),
                            market_label: mkt_lbl.clone(),
                            current_limit_value: rt.eff_threshold,
                            current_limit_display: cur_disp.clone(),
                            suggested_limit_value: suggested_val,
                            suggested_limit_display: sug_disp.clone(),
                            delta_value: delta_val,
                            delta_display: del_disp.clone(),
                            resulting_size_value: hi_disc_u,
                            resulting_size_display: sz_disp.clone(),
                            explanation: if lang == "ja" {
                                format!(
                                    "反発時の上限を維持する場合、{sz_disp} で下落時の下限を {cur_disp} から {sug_disp} 以下（{del_disp}、実測 {exact_note}）へ引き下げると適合します（自動適用していません）。"
                                )
                            } else {
                                format!(
                                    "Holding the rebound cap fixed, lowering '{}' from {cur_disp} to at most {sug_disp} ({del_disp}; exact {exact_note} at {sz_disp}) restores feasibility at {sz_disp} (not applied automatically).",
                                    rt.rule.label
                                )
                            },
                        });
                    }
                }
            }
        }
    }

    // 8. Build explicit preview offer for "Test this size in all three markets ($0)"
    let offer_point = selected_preview.as_ref().or(recommended_point.as_ref());
    let multi_market_test_offer = offer_point.map(|pt| {
        let mut proposed = base_sample.holdings_weights.clone();
        let new_tk_frac = pt.new_ticker_weight_pct / 100.0;
        let new_cash_frac = pt.new_proceeds_weight_pct / 100.0;
        if new_tk_frac <= 1e-8 {
            proposed.shift_remove(&ticker);
        } else {
            proposed.insert(ticker.clone(), new_tk_frac);
        }
        if new_cash_frac > 1e-8 {
            proposed.insert(proceeds_ticker.clone(), new_cash_frac);
        }
        let child_plans: Vec<MultiMarketChildPlan> = market_evidence
            .values()
            .map(|ev| MultiMarketChildPlan {
                market_col_key: ev.col_key.clone(),
                market_label: ev.col_label.clone(),
                parent_run_id: ev.parent_run_id.clone(),
                parent_label: ev.parent_label.clone(),
                preserved_locks: ev.preserved_locks.clone(),
                effective_date: ev.effective_date.clone(),
                branch_label: format!("Trim {ticker} {} · {}", pt.size_display, ev.col_label),
            })
            .collect();
        let base_cash_pct = base_sample
            .holdings_weights
            .get(&proceeds_ticker)
            .copied()
            .unwrap_or(0.0)
            * 100.0;
        let diff_summary = format!(
            "{ticker}: {:.3}% → {:.3}%, {proceeds_ticker}: {:.3}% → {:.3}%",
            w_base * 100.0,
            pt.new_ticker_weight_pct,
            base_cash_pct,
            pt.new_proceeds_weight_pct
        );
        let action_prompt = if lang == "ja" {
            format!(
                "{ticker} の {} 削減案を全 {} 市場で実行して検証（元の比較を維持・$0）",
                pt.size_display,
                child_plans.len()
            )
        } else {
            format!(
                "Test {} {ticker} trim in all {} markets (keep original comparison intact, $0)",
                pt.size_display,
                child_plans.len()
            )
        };
        MultiMarketTestOffer {
            ticker: ticker.clone(),
            proceeds_ticker: proceeds_ticker.clone(),
            size_value: pt.size_value,
            size_unit: pt.size_unit.clone(),
            size_display: pt.size_display.clone(),
            proposed_weights: proposed,
            position_diff_summary: diff_summary,
            child_market_plans: child_plans,
            preserves_comparison_id: comparison_id.map(str::to_string),
            estimated_cost_usd: 0.0,
            action_mode: "test_size_across_markets".to_string(),
            action_prompt,
        }
    });

    // 9. Build exact EN/JA headline & detailed Markdown summary
    let intervals = if cont_feasible {
        vec![SizingInterval {
            continuous_min: cont_lo_u,
            continuous_max: cont_hi_u,
            discrete_min: disc_lo_u,
            discrete_max: disc_hi_u,
        }]
    } else {
        Vec::new()
    };

    let (headline, summary_markdown) = build_sizing_markdown(
        status,
        &ticker,
        &proceeds_ticker,
        &unit,
        inc,
        ref_size_pct * unit_per_pct_holding,
        current_example_point.feasible,
        cont_feasible.then_some((cont_lo_u, cont_hi_u)),
        disc_lo_u.zip(disc_hi_u),
        lower_binding_constraint.as_ref(),
        upper_binding_constraint.as_ref(),
        recommended_point.as_ref(),
        selected_preview.as_ref(),
        &adjacent_excluded,
        &relaxation_suggestions,
        &all_bounds,
        &missing_market_reasons,
        ccy,
        lang,
    );

    let precond_notes = vec![format!(
        "Verified single-holding transfer {ticker} ({:.2}% → {:.2}%) to zero-return {proceeds_ticker} across {} matched markets with exact additive by_ticker_total consistency.",
        w_base * 100.0,
        w_alt * 100.0,
        market_evidence.len()
    )];

    PositionSizingResult {
        status: status.to_string(),
        ticker,
        proceeds_ticker: proceeds_ticker.clone(),
        size_unit: unit,
        increment: inc,
        objective,
        current_example_size: Some(current_example_u),
        current_example_feasible,
        continuous_min: cont_feasible.then_some(cont_lo_u),
        continuous_max: cont_feasible.then_some(cont_hi_u),
        discrete_min: disc_lo_u,
        discrete_max: disc_hi_u,
        intervals,
        lower_binding_constraint,
        upper_binding_constraint,
        all_bounds,
        recommended_point,
        upper_boundary_point,
        current_example_point: Some(current_example_point),
        selected_preview,
        adjacent_excluded,
        relaxation_suggestions,
        preconditions: PositionSizingPreconditionCheck {
            passed: true,
            method: "pinned_additive_verified".to_string(),
            reference_size_pct: Some(ref_size_pct),
            reference_ticker_weight_pct: Some(w_base * 100.0),
            alternate_ticker_weight_pct: Some(w_alt * 100.0),
            proceeds_ticker: Some(proceeds_ticker),
            reasons: precond_notes,
            missing_inputs: missing_market_reasons,
        },
        multi_market_test_offer,
        headline,
        summary_markdown,
        currency: ccy.to_string(),
        verification_basis: "pinned_additive_verified".to_string(),
        warnings,
    }
}

fn format_signed_money_or_unit(rep: f64, pct: f64, unit: &str, ccy: &str) -> String {
    match unit {
        "reporting_money" => format_signed_money(rep, ccy),
        "pct_points" => format!("{:+.4} pp", pct * 100.0),
        _ => format!("{:+.4}%", pct * 100.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sizing_markdown(
    status: &str,
    ticker: &str,
    proceeds_ticker: &str,
    unit: &str,
    inc: f64,
    current_example_u: f64,
    current_feasible: bool,
    cont_range: Option<(f64, f64)>,
    disc_range: Option<(f64, f64)>,
    lower_bind: Option<&SizingConstraintBound>,
    upper_bind: Option<&SizingConstraintBound>,
    recommended: Option<&SizingCandidatePoint>,
    preview: Option<&SizingCandidatePoint>,
    adjacent_excluded: &[SizingCandidatePoint],
    relaxations: &[SizingRelaxationSuggestion],
    all_bounds: &[SizingConstraintBound],
    missing_reasons: &[String],
    ccy: &str,
    lang: &str,
) -> (String, String) {
    let unit_lbl = match (unit, lang == "ja") {
        ("pct_of_holding", true) => format!("{ticker} 保有量の%"),
        ("pct_of_holding", false) => format!("of original {ticker} holding"),
        ("weight_pp", true) => "ポートフォリオ比率 (pp)".to_string(),
        ("weight_pp", false) => "pp of portfolio weight".to_string(),
        ("cash", true) => format!("売却額 ({ccy})"),
        ("cash", false) => format!("proceeds ({ccy})"),
        _ => unit.to_string(),
    };
    let cur_disp = format_size_display(current_example_u, unit, inc, ccy);

    let headline = match status {
        "feasible" => {
            let (dlo, dhi) = disc_range.unwrap_or((0.0, 0.0));
            let (clo, chi) = cont_range.unwrap_or((dlo, dhi));
            let rec_disp = recommended
                .map(|r| r.size_display.clone())
                .unwrap_or_else(|| format_size_display(dlo, unit, inc, ccy));
            let dlo_s = format_size_display(dlo, unit, inc, ccy);
            let dhi_s = format_size_display(dhi, unit, inc, ccy);
            let lo_mkt = lower_bind
                .map(|b| b.market_label.as_str())
                .unwrap_or("lower bound");
            let hi_mkt = upper_bind
                .map(|b| b.market_label.as_str())
                .unwrap_or("upper bound");
            if lang == "ja" {
                format!(
                    "適合範囲は {dlo_s}〜{dhi_s}（{unit_lbl}、連続解 {clo:.6}%〜{chi:.6}%）。最小適合サイズは {rec_disp}（下限制約: {lo_mkt}、上限制約: {hi_mkt}）。"
                )
            } else {
                format!(
                    "Feasible range: {dlo_s}–{dhi_s} {unit_lbl} (continuous {clo:.6}%–{chi:.6}%). Smallest feasible trim: {rec_disp} (lower edge set by {lo_mkt}; upper edge set by {hi_mkt})."
                )
            }
        }
        "incomplete" => {
            if lang == "ja" {
                format!(
                    "対象市場の一部が欠落しているため適合範囲を確定できません（{}）。",
                    missing_reasons.join("・")
                )
            } else {
                format!(
                    "Incomplete market coverage prevents certifying a feasible range ({}).",
                    missing_reasons.join("; ")
                )
            }
        }
        _ => {
            let lo_note = lower_bind
                .and_then(|b| {
                    b.continuous_size
                        .map(|v| format!("{:.6}% ({})", v, b.market_label))
                })
                .unwrap_or_else(|| "lower bound".to_string());
            let hi_note = upper_bind
                .and_then(|b| {
                    b.continuous_size
                        .map(|v| format!("{:.6}% ({})", v, b.market_label))
                })
                .unwrap_or_else(|| "upper bound".to_string());
            if lang == "ja" {
                format!(
                    "適合するサイズはありません。必要な下限 {lo_note} が許容上限 {hi_note} を上回っています（条件は自動緩和していません）。"
                )
            } else {
                format!(
                    "No trim size meets all active limits simultaneously: required lower bound {lo_note} exceeds permitted upper bound {hi_note} (no limit relaxed automatically)."
                )
            }
        }
    };

    let mut md = format!("**{headline}**\n\n");

    if let Some(rec) = recommended {
        let effects_str: Vec<String> = rec
            .per_market_effects
            .iter()
            .map(|e| format!("{}: **{}**", e.market_label, e.delta_display))
            .collect();
        if lang == "ja" {
            md.push_str(&format!(
                "- **{}（{}）:** `{ticker}` {:.3}% / `{proceeds_ticker}` {:.3}% — {}（新規実行なし・$0）\n",
                rec.label,
                rec.size_display,
                rec.new_ticker_weight_pct,
                rec.new_proceeds_weight_pct,
                effects_str.join(" · ")
            ));
            md.push_str(&format!(
                "- **現在の比較例（{cur_disp}）:** {}\n",
                if current_feasible {
                    "条件適合"
                } else {
                    "条件未達"
                }
            ));
        } else {
            md.push_str(&format!(
                "- **{} ({}):** `{ticker}` {:.3}% of NAV, `{proceeds_ticker}` {:.3}% of NAV — {} (pinned additive evidence, 0 new runs, $0).\n",
                rec.label,
                rec.size_display,
                rec.new_ticker_weight_pct,
                rec.new_proceeds_weight_pct,
                effects_str.join(" · ")
            ));
            md.push_str(&format!(
                "- **Current example ({cur_disp}):** {}\n",
                if current_feasible {
                    "meets all active limits"
                } else {
                    "fails at least one active limit"
                }
            ));
        }
    }

    if let Some(pv) = preview {
        let effects_str: Vec<String> = pv
            .per_market_effects
            .iter()
            .map(|e| format!("{}: {}", e.market_label, e.delta_display))
            .collect();
        md.push_str(&format!(
            "- **{}:** `{ticker}` {:.3}% / `{proceeds_ticker}` {:.3}% — {} ({})\n",
            pv.label,
            pv.new_ticker_weight_pct,
            pv.new_proceeds_weight_pct,
            effects_str.join(" · "),
            if pv.feasible { "PASS" } else { "FAIL" }
        ));
    }

    if !adjacent_excluded.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**境界外の隣接サイズ検証:**\n"
        } else {
            "\n**Adjacent Excluded Size Checks:**\n"
        });
        for adj in adjacent_excluded {
            md.push_str(&format!(
                "- **{}:** {}\n",
                adj.size_display,
                adj.failed_reasons.join("; ")
            ));
        }
    }

    if !relaxations.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**適合回復のための最小条件緩和案（いずれか1つのみ変更・自動適用なし）:**\n"
        } else {
            "\n**Smallest Single-Limit Relaxations to Restore Feasibility (Informational Only — Not Applied):**\n"
        });
        for r in relaxations {
            md.push_str(&format!("- {}\n", r.explanation));
        }
    }

    if !all_bounds.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**制約別の算出式:**\n"
        } else {
            "\n**Constraint Bound Equations:**\n"
        });
        for b in all_bounds {
            let tag = if b.is_binding {
                if lang == "ja" {
                    " [制約境界]"
                } else {
                    " [BINDING]"
                }
            } else {
                ""
            };
            md.push_str(&format!(
                "- **{} ({}){}:** {}\n",
                b.market_label, b.rule_label, tag, b.equation
            ));
        }
    }

    (headline, md)
}
