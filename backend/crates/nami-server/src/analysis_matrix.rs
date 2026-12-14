//! Phase 76: Multi-case ranking, permutation-invariant 2×2 Portfolio × Market-Assumptions
//! matched comparison matrix, interaction attribution, and zero-cost missing-cell offers.
//!
//! All grouping and matching runs strictly on normalized holdings weights and economic factor
//! shock vectors — never on mutable labels or run creation order — so every permutation of
//! inputs yields identical economic comparisons while preserving click order independently.

use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisOperationKind, AnalysisRunRecord, ComparisonAxisEntry, ComparisonCaseRankRow,
    ComparisonInteractionDetail, ComparisonMatrixCell, ComparisonMatrixDiff, ComparisonMatrixView,
    ComparisonRankingSummary, MissingCaseOffer,
};
use nami_core::portfolio::is_usd_cash_ticker;
use serde_json::Value;

use crate::analysis_service::{
    format_factor_val, format_money, format_signed_money, translate_run_amount,
};

fn run_total_pnl(run: &AnalysisRunRecord) -> Option<f64> {
    run.payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
}

fn run_by_ticker_total(run: &AnalysisRunRecord) -> IndexMap<String, f64> {
    let mut out = IndexMap::new();
    if let Some(obj) = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("by_ticker_total"))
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

/// Canonical order-independent holdings signature (sorted non-zero weights rounded to 1e-7).
pub fn canonical_portfolio_sig(run: &AnalysisRunRecord) -> String {
    let mut entries: Vec<(String, i64)> = run
        .holdings_weights
        .iter()
        .filter(|(_, &w)| w.abs() > 1e-8)
        .map(|(k, &w)| (k.trim().to_ascii_uppercase(), (w * 1e7).round() as i64))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
        .into_iter()
        .map(|(k, w)| format!("{k}:{w}"))
        .collect::<Vec<_>>()
        .join("|")
}

/// Canonical order-independent economic shock signature (sorted non-zero shocks rounded to 1e-7).
/// Ignores lock metadata and branch labels so lock-only differences map to the same shock column.
pub fn canonical_shock_sig(run: &AnalysisRunRecord) -> String {
    let mut entries: Vec<(String, i64)> = run
        .factor_shocks
        .iter()
        .filter(|(_, &v)| v.abs() > 1e-9)
        .map(|(k, &v)| (k.trim().to_ascii_uppercase(), (v * 1e7).round() as i64))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
        .into_iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join("|")
}

/// Compare two economic shock maps cleanly (ignoring zero-valued absent keys and locks).
pub fn shocks_economically_equal(a: &IndexMap<String, f64>, b: &IndexMap<String, f64>) -> bool {
    let mut keys: Vec<String> = a.keys().chain(b.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().all(|k| {
        let va = a.get(&k).copied().unwrap_or(0.0);
        let vb = b.get(&k).copied().unwrap_or(0.0);
        (va - vb).abs() <= 1e-8
    })
}

/// Compare two normalized holdings weight maps cleanly (ignoring zero-weight entries).
pub fn holdings_economically_equal(a: &IndexMap<String, f64>, b: &IndexMap<String, f64>) -> bool {
    let mut keys: Vec<String> = a.keys().chain(b.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().all(|k| {
        let va = a.get(&k).copied().unwrap_or(0.0);
        let vb = b.get(&k).copied().unwrap_or(0.0);
        (va - vb).abs() <= 1e-7
    })
}

fn cash_weight_sum(run: &AnalysisRunRecord) -> f64 {
    run.holdings_weights
        .iter()
        .filter(|(k, _)| is_usd_cash_ticker(k) || k.to_ascii_uppercase().starts_with("CASH-"))
        .map(|(_, &w)| w.max(0.0))
        .sum()
}

fn non_cash_holding_count(run: &AnalysisRunRecord) -> usize {
    run.holdings_weights
        .iter()
        .filter(|(k, &w)| {
            w.abs() > 1e-8 && !is_usd_cash_ticker(k) && !k.to_ascii_uppercase().starts_with("CASH-")
        })
        .count()
}

/// Canonical portfolio axis label derived strictly from holdings diff vs the reference portfolio.
fn describe_portfolio_row(
    ref_run: &AnalysisRunRecord,
    row_run: &AnalysisRunRecord,
    is_reference: bool,
    lang: &str,
) -> String {
    if is_reference {
        return if lang == "ja" {
            "フル保有（元ポートフォリオ）".to_string()
        } else {
            "Full book".to_string()
        };
    }
    let mut diffs: Vec<(String, f64, f64)> = Vec::new();
    let mut keys: Vec<String> = ref_run
        .holdings_weights
        .keys()
        .chain(row_run.holdings_weights.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let wa = ref_run.holdings_weights.get(&k).copied().unwrap_or(0.0);
        let wb = row_run.holdings_weights.get(&k).copied().unwrap_or(0.0);
        if (wb - wa).abs() > 1e-5 {
            diffs.push((k, wa, wb));
        }
    }
    let non_cash_trims: Vec<&(String, f64, f64)> = diffs
        .iter()
        .filter(|(k, wa, wb)| {
            !is_usd_cash_ticker(k) && !k.to_ascii_uppercase().starts_with("CASH-") && *wb < *wa
        })
        .collect();
    let cash_adds: Vec<&(String, f64, f64)> = diffs
        .iter()
        .filter(|(k, wa, wb)| {
            (is_usd_cash_ticker(k) || k.to_ascii_uppercase().starts_with("CASH-")) && *wb > *wa
        })
        .collect();

    if non_cash_trims.len() == 1 {
        let (tk, wa, wb) = non_cash_trims[0];
        let cash_suffix = cash_adds
            .first()
            .map(|(ck, _, _)| format!(" → {ck}"))
            .unwrap_or_default();
        if *wb <= 1e-7 {
            return if lang == "ja" {
                format!("{tk} 全額売却{cash_suffix}")
            } else {
                format!("Exit {tk}{cash_suffix}")
            };
        }
        let rel_pct = ((wa - wb) / wa.max(1e-9)) * 100.0;
        let rel_str = if (rel_pct - rel_pct.round()).abs() < 0.05 {
            format!("{:.0}%", rel_pct.round())
        } else {
            format!("{rel_pct:.1}%")
        };
        return if lang == "ja" {
            format!("{tk} −{rel_str}削減{cash_suffix}")
        } else {
            format!("Trim {tk} −{rel_str}{cash_suffix}")
        };
    }
    if !diffs.is_empty() {
        let parts: Vec<String> = diffs
            .iter()
            .take(3)
            .map(|(k, wa, wb)| format!("{k} {:.1}%→{:.1}%", wa * 100.0, wb * 100.0))
            .collect();
        return parts.join(", ");
    }
    row_run.branch_label.clone()
}

/// Canonical market-assumption column label derived strictly from shock diff vs the reference column.
fn describe_shock_col(
    ref_run: &AnalysisRunRecord,
    col_run: &AnalysisRunRecord,
    is_reference: bool,
    col_idx: usize,
    lang: &str,
) -> String {
    if is_reference {
        return if lang == "ja" {
            "元のショック前提".to_string()
        } else {
            "Original shocks".to_string()
        };
    }
    let mut changed: Vec<String> = Vec::new();
    let mut keys: Vec<String> = ref_run
        .factor_shocks
        .keys()
        .chain(col_run.factor_shocks.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    for fk in keys {
        let a = ref_run.factor_shocks.get(&fk).copied().unwrap_or(0.0);
        let b = col_run.factor_shocks.get(&fk).copied().unwrap_or(0.0);
        if (b - a).abs() > 1e-8 {
            changed.push(format!("{fk} {}", format_factor_val(&fk, b)));
        }
    }
    if changed.is_empty() {
        return if lang == "ja" {
            format!("前提セット {}", col_idx + 1)
        } else {
            format!("Assumption set {}", col_idx + 1)
        };
    }
    let short_summary = changed.into_iter().take(2).collect::<Vec<_>>().join(", ");
    if lang == "ja" {
        format!("変更後ショック（{short_summary}）")
    } else {
        format!("Edited shocks ({short_summary})")
    }
}

/// Build short, distinguishable captions for every run so identically named branches
/// (e.g., two `"Trim PLTR -10% -> CASH-USD"` runs under different shocks) stay unambiguous
/// across sorting, swapping, language changes, and UI chips.
pub fn build_distinguishable_labels(
    runs: &[AnalysisRunRecord],
    lang: &str,
) -> IndexMap<String, String> {
    let (row_sigs, col_sigs, row_labels, col_labels) = resolve_canonical_axes(runs, lang);
    let mut out = IndexMap::new();
    let multi_rows = row_sigs.len() > 1;
    let multi_cols = col_sigs.len() > 1;

    for r in runs {
        let psig = canonical_portfolio_sig(r);
        let ssig = canonical_shock_sig(r);
        let r_lbl = row_labels
            .get(&psig)
            .cloned()
            .unwrap_or_else(|| r.branch_label.clone());
        let c_lbl = col_labels
            .get(&ssig)
            .cloned()
            .unwrap_or_else(|| r.branch_label.clone());
        let caption = if multi_rows && multi_cols {
            let short_col = if col_sigs.first().map(|s| s == &ssig).unwrap_or(false) {
                if lang == "ja" {
                    "元の前提"
                } else {
                    "original shocks"
                }
            } else if lang == "ja" {
                "変更後の前提"
            } else {
                "edited shocks"
            };
            format!("{r_lbl} · {short_col}")
        } else if multi_rows {
            r_lbl
        } else if multi_cols {
            c_lbl
        } else {
            r.branch_label.clone()
        };
        out.insert(r.run_id.clone(), caption);
    }
    out
}

/// Canonical permutation-invariant ordering of portfolio rows and shock columns.
/// Guarantees all 24 permutations of (A, B, C, D) produce the EXACT same row/col indices!
#[allow(clippy::type_complexity)]
fn resolve_canonical_axes(
    runs: &[AnalysisRunRecord],
    lang: &str,
) -> (
    Vec<String>,
    Vec<String>,
    IndexMap<String, String>,
    IndexMap<String, String>,
) {
    let mut by_portfolio: IndexMap<String, Vec<&AnalysisRunRecord>> = IndexMap::new();
    let mut by_shock: IndexMap<String, Vec<&AnalysisRunRecord>> = IndexMap::new();
    for r in runs {
        by_portfolio
            .entry(canonical_portfolio_sig(r))
            .or_default()
            .push(r);
        by_shock.entry(canonical_shock_sig(r)).or_default().push(r);
    }

    // Order portfolio rows deterministically (independent of input slice order!):
    //   1. Contains an Origin run first
    //   2. Lower cash-proceeds weight first (Full book before Trimmed before Full Exit)
    //   3. More non-cash holdings first
    //   4. Lexical signature tiebreaker
    let mut row_sigs: Vec<String> = by_portfolio.keys().cloned().collect();
    row_sigs.sort_by(|sa, sb| {
        let ra = &by_portfolio[sa];
        let rb = &by_portfolio[sb];
        let orig_a = ra
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let orig_b = rb
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let cash_a = (cash_weight_sum(ra[0]) * 1e6).round() as i64;
        let cash_b = (cash_weight_sum(rb[0]) * 1e6).round() as i64;
        let n_a = non_cash_holding_count(ra[0]);
        let n_b = non_cash_holding_count(rb[0]);
        orig_b
            .cmp(&orig_a)
            .then_with(|| cash_a.cmp(&cash_b))
            .then_with(|| n_b.cmp(&n_a))
            .then_with(|| sa.cmp(sb))
    });

    // Order shock columns deterministically (independent of input slice order!):
    //   1. Contains an Origin run first
    //   2. Fewer locked factors first (unedited shocks before user-locked shock edits)
    //   3. Lexical signature tiebreaker
    let mut col_sigs: Vec<String> = by_shock.keys().cloned().collect();
    col_sigs.sort_by(|sa, sb| {
        let ra = &by_shock[sa];
        let rb = &by_shock[sb];
        let orig_a = ra
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let orig_b = rb
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let locks_a = ra.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
        let locks_b = rb.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
        orig_b
            .cmp(&orig_a)
            .then_with(|| locks_a.cmp(&locks_b))
            .then_with(|| sa.cmp(sb))
    });

    let ref_row_run = row_sigs
        .first()
        .and_then(|s| by_portfolio[s].first().copied());
    let mut row_labels = IndexMap::new();
    for (idx, sig) in row_sigs.iter().enumerate() {
        let sample = by_portfolio[sig][0];
        let lbl = ref_row_run
            .map(|rr| describe_portfolio_row(rr, sample, idx == 0, lang))
            .unwrap_or_else(|| sample.branch_label.clone());
        row_labels.insert(sig.clone(), lbl);
    }

    let ref_col_run = col_sigs.first().and_then(|s| by_shock[s].first().copied());
    let mut col_labels = IndexMap::new();
    for (idx, sig) in col_sigs.iter().enumerate() {
        let sample = by_shock[sig][0];
        let lbl = ref_col_run
            .map(|rc| describe_shock_col(rc, sample, idx == 0, idx, lang))
            .unwrap_or_else(|| sample.branch_label.clone());
        col_labels.insert(sig.clone(), lbl);
    }

    (row_sigs, col_sigs, row_labels, col_labels)
}

/// Rank all requested runs strictly on the requested signed P&L metric while preserving click
/// order (`input_order_idx`) and explicitly flagging ties and winner-vs-runner-up differences.
pub fn build_ranking_summary(
    runs: &[AnalysisRunRecord],
    ccy: &str,
    sort_metric: &str,
    lang: &str,
) -> Option<ComparisonRankingSummary> {
    if runs.len() < 2 {
        return None;
    }
    let labels = build_distinguishable_labels(runs, lang);
    let mut indexed: Vec<(usize, &AnalysisRunRecord, Option<f64>, Option<f64>)> = runs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let pct = run_total_pnl(r);
            let rep = pct.zip(run_nav_in_ccy(r, ccy)).map(|(p, n)| p * n);
            (i, r, pct, rep)
        })
        .collect();

    // Sort by signed P&L (highest signed P&L = smallest loss / largest gain for "smallest_loss"
    // or "signed_pnl"; lowest signed P&L first for "largest_loss"). Deterministic tiebreaker on
    // canonical portfolio/shock sig + run_id.
    let largest_loss_first = sort_metric == "largest_loss";
    indexed.sort_by(|a, b| {
        let va = a.2.unwrap_or(f64::NEG_INFINITY);
        let vb = b.2.unwrap_or(f64::NEG_INFINITY);
        let primary = if largest_loss_first {
            va.total_cmp(&vb)
        } else {
            vb.total_cmp(&va)
        };
        primary
            .then_with(|| canonical_portfolio_sig(a.1).cmp(&canonical_portfolio_sig(b.1)))
            .then_with(|| canonical_shock_sig(a.1).cmp(&canonical_shock_sig(b.1)))
            .then_with(|| a.1.run_id.cmp(&b.1.run_id))
    });

    let best_pct = indexed[0].2;
    let best_rep = indexed[0].3;
    let mut rows = Vec::with_capacity(indexed.len());
    let mut current_rank = 1usize;
    let mut tied_winner_ids = vec![indexed[0].1.run_id.clone()];

    for (pos, (orig_idx, r, pct, rep)) in indexed.iter().enumerate() {
        let is_tied = pos > 0
            && match (indexed[pos - 1].2, *pct) {
                (Some(prev), Some(cur)) => (cur - prev).abs() <= 1e-9,
                _ => false,
            };
        if pos > 0 && !is_tied {
            current_rank = pos + 1;
        }
        if current_rank == 1 && pos > 0 {
            tied_winner_ids.push(r.run_id.clone());
        }
        let gap_best_pct = match (best_pct, *pct) {
            (Some(b), Some(c)) => Some(c - b),
            _ => None,
        };
        let gap_best_rep = match (best_rep, *rep) {
            (Some(b), Some(c)) => Some(c - b),
            _ => None,
        };
        let gap_prev_pct = if pos > 0 {
            match (indexed[pos - 1].2, *pct) {
                (Some(p), Some(c)) => Some(c - p),
                _ => None,
            }
        } else {
            Some(0.0)
        };
        let gap_prev_rep = if pos > 0 {
            match (indexed[pos - 1].3, *rep) {
                (Some(p), Some(c)) => Some(c - p),
                _ => None,
            }
        } else {
            best_rep.map(|_| 0.0)
        };
        rows.push(ComparisonCaseRankRow {
            rank: current_rank,
            run_id: r.run_id.clone(),
            label: r.branch_label.clone(),
            distinguishable_label: labels
                .get(&r.run_id)
                .cloned()
                .unwrap_or_else(|| r.branch_label.clone()),
            input_order_idx: *orig_idx,
            pnl_pct: *pct,
            pnl_reporting: *rep,
            gap_vs_best_pct: gap_best_pct,
            gap_vs_best_reporting: gap_best_rep,
            gap_vs_prev_pct: gap_prev_pct,
            gap_vs_prev_reporting: gap_prev_rep,
            is_tied_with_prev: is_tied,
            portfolio_sig: canonical_portfolio_sig(r),
            shock_sig: canonical_shock_sig(r),
        });
    }

    let has_tie_for_first = tied_winner_ids.len() > 1;
    let winner = indexed[0].1;
    let runner_up = indexed
        .iter()
        .skip(1)
        .find(|(_, r, _, _)| !tied_winner_ids.contains(&r.run_id))
        .or_else(|| indexed.get(1));

    let (runner_id, runner_lbl, lead_pct, lead_rep, diff_summary) = if let Some((
        _,
        ru,
        rpct,
        rrep,
    )) = runner_up
    {
        let lp = match (best_pct, *rpct) {
            (Some(w), Some(r)) => Some(w - r),
            _ => None,
        };
        let lr = match (best_rep, *rrep) {
            (Some(w), Some(r)) => Some(w - r),
            _ => None,
        };
        let same_h = holdings_economically_equal(&winner.holdings_weights, &ru.holdings_weights);
        let same_s = shocks_economically_equal(&winner.factor_shocks, &ru.factor_shocks);
        let summary = match (same_h, same_s) {
            (false, false) => {
                if lang == "ja" {
                    "上位2ケース間ではポートフォリオ配分と市場ショック前提の両方が異なります。"
                        .to_string()
                } else {
                    "Both portfolio allocation and market shock assumptions differ between the top two cases."
                        .to_string()
                }
            }
            (false, true) => {
                if lang == "ja" {
                    "上位2ケース間ではポートフォリオ配分のみが異なります（市場ショックは同一）。"
                        .to_string()
                } else {
                    "Only portfolio allocation differs between the top two cases (market shocks are identical)."
                        .to_string()
                }
            }
            (true, false) => {
                if lang == "ja" {
                    "上位2ケース間では市場ショック前提のみが異なります（保有構成は同一）。"
                        .to_string()
                } else {
                    "Only market shock assumptions differ between the top two cases (holdings are identical)."
                        .to_string()
                }
            }
            (true, true) => {
                if lang == "ja" {
                    "上位2ケースの保有構成・市場ショック前提は同一です。".to_string()
                } else {
                    "Holdings and market shock assumptions are identical between the top two cases."
                        .to_string()
                }
            }
        };
        (
            Some(ru.run_id.clone()),
            Some(
                labels
                    .get(&ru.run_id)
                    .cloned()
                    .unwrap_or_else(|| ru.branch_label.clone()),
            ),
            lp,
            lr,
            summary,
        )
    } else {
        (None, None, None, None, String::new())
    };

    Some(ComparisonRankingSummary {
        metric: sort_metric.to_string(),
        case_count: runs.len(),
        winner_run_id: winner.run_id.clone(),
        winner_label: labels
            .get(&winner.run_id)
            .cloned()
            .unwrap_or_else(|| winner.branch_label.clone()),
        runner_up_run_id: runner_id,
        runner_up_label: runner_lbl,
        lead_over_runner_up_pct: lead_pct,
        lead_over_runner_up_reporting: lead_rep,
        has_tie_for_first,
        tied_winner_ids,
        winner_vs_runner_up_diff_summary: diff_summary,
        rows,
    })
}

/// Build the permutation-invariant Portfolio × Market-Assumptions matched matrix when the
/// comparison set spans >= 2 distinct portfolio holdings AND >= 2 distinct shock vectors
/// (or when explicitly requested). Detects missing cells and generates `$0` completion offers.
pub fn build_matched_matrix(
    runs: &[AnalysisRunRecord],
    ccy: &str,
    lang: &str,
) -> Option<ComparisonMatrixView> {
    if runs.len() < 3 {
        return None;
    }
    let (row_sigs, col_sigs, row_labels, col_labels) = resolve_canonical_axes(runs, lang);
    if row_sigs.len() < 2 || col_sigs.len() < 2 {
        return None;
    }

    let labels = build_distinguishable_labels(runs, lang);
    // Map (row_idx, col_idx) -> matching run (dedup duplicates cleanly, prefer earliest/canonical)
    let mut grid: IndexMap<(usize, usize), &AnalysisRunRecord> = IndexMap::new();
    for r in runs {
        let psig = canonical_portfolio_sig(r);
        let ssig = canonical_shock_sig(r);
        if let (Some(ri), Some(ci)) = (
            row_sigs.iter().position(|s| s == &psig),
            col_sigs.iter().position(|s| s == &ssig),
        ) {
            grid.entry((ri, ci)).or_insert(r);
        }
    }

    // Check comparability / confounding across the grid
    let mut comparability_warnings = Vec::new();
    let mut confounding_warnings = Vec::new();
    let first = &runs[0];
    let nav0 = run_nav_in_ccy(first, ccy);
    for r in runs.iter().skip(1) {
        let nr = run_nav_in_ccy(r, ccy);
        if let (Some(n0), Some(n1)) = (nav0, nr) {
            if (n0 - n1).abs() > 1e-4_f64.max(n0.abs() * 1e-6) {
                let w = if lang == "ja" {
                    "比較対象間で基準NAVが異なります。金額差には規模効果が含まれます。".to_string()
                } else {
                    "Pinned NAV differs across compared cases; monetary deltas include portfolio-size effects."
                        .to_string()
                };
                if !confounding_warnings.contains(&w) {
                    confounding_warnings.push(w);
                }
            }
        }
        if r.effective_pricing_date != first.effective_pricing_date
            || r.effective_fx_date != first.effective_fx_date
            || r.effective_factor_date != first.effective_factor_date
        {
            let w = if lang == "ja" {
                "比較対象間で価格・為替・ファクター基準日が異なります。純粋な要因比較には同一基準日への統一が必要です。"
                    .to_string()
            } else {
                "Pricing, FX, or factor dates differ across compared cases; date differences may confound pure allocation/shock attribution."
                    .to_string()
            };
            if !confounding_warnings.contains(&w) {
                confounding_warnings.push(w);
            }
        }
        if r.horizon_label != first.horizon_label || r.model_version != first.model_version {
            let w = if lang == "ja" {
                "比較対象間でホライズンまたはモデルバージョンが異なります。".to_string()
            } else {
                "Horizon or model version differs across compared cases.".to_string()
            };
            if !confounding_warnings.contains(&w) {
                confounding_warnings.push(w);
            }
        }
        if r.data_complete == Some(false) || r.excluded_balance_count > 0 {
            let w = if lang == "ja" {
                "一部のケースに未カバーまたは除外残高が含まれています。".to_string()
            } else {
                "One or more compared cases have partial coverage or excluded balances.".to_string()
            };
            if !comparability_warnings.contains(&w) {
                comparability_warnings.push(w);
            }
        }
    }

    let rows: Vec<ComparisonAxisEntry> = row_sigs
        .iter()
        .map(|s| ComparisonAxisEntry {
            key: s.clone(),
            label: row_labels[s].clone(),
        })
        .collect();
    let cols: Vec<ComparisonAxisEntry> = col_sigs
        .iter()
        .map(|s| ComparisonAxisEntry {
            key: s.clone(),
            label: col_labels[s].clone(),
        })
        .collect();

    // Build all cells + explicit $0 missing-cell offers!
    let mut cells = Vec::with_capacity(row_sigs.len() * col_sigs.len());
    let mut missing_cells_count = 0usize;
    for (ri, r_entry) in rows.iter().enumerate() {
        for (ci, c_entry) in cols.iter().enumerate() {
            if let Some(run) = grid.get(&(ri, ci)).copied() {
                let pct = run_total_pnl(run);
                let rep = pct.zip(run_nav_in_ccy(run, ccy)).map(|(p, n)| p * n);
                cells.push(ComparisonMatrixCell {
                    row_idx: ri,
                    col_idx: ci,
                    row_key: r_entry.key.clone(),
                    row_label: r_entry.label.clone(),
                    col_key: c_entry.key.clone(),
                    col_label: c_entry.label.clone(),
                    run_id: Some(run.run_id.clone()),
                    run_label: Some(run.branch_label.clone()),
                    distinguishable_label: labels.get(&run.run_id).cloned(),
                    pnl_pct: pct,
                    pnl_reporting: rep,
                    status: "present".to_string(),
                    missing_offer: None,
                });
            } else {
                missing_cells_count += 1;
                // Find shock parent in same column (prefer row 0) and portfolio source in same row (prefer col 0)
                let shock_parent = (0..rows.len()).find_map(|r2| grid.get(&(r2, ci)).copied());
                let port_source = (0..cols.len()).find_map(|c2| grid.get(&(ri, c2)).copied());
                let offer = match (shock_parent, port_source) {
                    (Some(sp), Some(ps)) => {
                        let diff_summary = format_position_diff_summary(sp, ps);
                        let offer_label = if lang == "ja" {
                            format!("{} × {}", r_entry.label, c_entry.label)
                        } else {
                            format!("{} · {}", r_entry.label, c_entry.label)
                        };
                        let action_prompt = if lang == "ja" {
                            format!(
                                "不足しているケースを実行（ショック親: {}、ポートフォリオ: {}）",
                                sp.run_id, ps.run_id
                            )
                        } else {
                            format!(
                                "Run the missing case ({} under {} shocks, keeping all locks)",
                                r_entry.label, c_entry.label
                            )
                        };
                        Some(MissingCaseOffer {
                            label: offer_label,
                            parent_run_id: sp.run_id.clone(),
                            parent_label: labels
                                .get(&sp.run_id)
                                .cloned()
                                .unwrap_or_else(|| sp.branch_label.clone()),
                            portfolio_source_run_id: ps.run_id.clone(),
                            portfolio_source_label: labels
                                .get(&ps.run_id)
                                .cloned()
                                .unwrap_or_else(|| ps.branch_label.clone()),
                            position_diff_summary: diff_summary,
                            preserved_locks: sp.locked_factors.clone(),
                            effective_date: sp
                                .effective_pricing_date
                                .clone()
                                .or_else(|| sp.requested_as_of_date.clone()),
                            estimated_cost_usd: 0.0,
                            action_mode: "complete_matrix_cell".to_string(),
                            action_prompt,
                        })
                    }
                    _ => None,
                };
                cells.push(ComparisonMatrixCell {
                    row_idx: ri,
                    col_idx: ci,
                    row_key: r_entry.key.clone(),
                    row_label: r_entry.label.clone(),
                    col_key: c_entry.key.clone(),
                    col_label: c_entry.label.clone(),
                    run_id: None,
                    run_label: None,
                    distinguishable_label: None,
                    pnl_pct: None,
                    pnl_reporting: None,
                    status: "missing".to_string(),
                    missing_offer: offer,
                });
            }
        }
    }

    // Portfolio change effect (Row 1 - Row 0) under each shock column
    let mut portfolio_effects_by_col = Vec::new();
    for (ci, c_entry) in cols.iter().enumerate() {
        let base_r = grid.get(&(0, ci)).copied();
        let targ_r = grid.get(&(1, ci)).copied();
        match (base_r, targ_r) {
            (Some(a), Some(b)) => {
                let pa = run_total_pnl(a);
                let pb = run_total_pnl(b);
                let ra = pa.zip(run_nav_in_ccy(a, ccy)).map(|(p, n)| p * n);
                let rb = pb.zip(run_nav_in_ccy(b, ccy)).map(|(p, n)| p * n);
                let dp = pa.zip(pb).map(|(x, y)| y - x);
                let dr = ra.zip(rb).map(|(x, y)| y - x);
                let val_s = dr
                    .map(|v| format_signed_money(v, ccy))
                    .or_else(|| dp.map(|v| format!("{:+.4} pp", v * 100.0)))
                    .unwrap_or_else(|| "—".to_string());
                let explanation = if lang == "ja" {
                    format!(
                        "{}の下で {} は {} に比べて {}（{:+.4} pp）改善しました。",
                        c_entry.label,
                        rows[1].label,
                        rows[0].label,
                        val_s,
                        dp.unwrap_or(0.0) * 100.0
                    )
                } else {
                    format!(
                        "Under {}, {} vs {} changes P&L by {} ({:+.4} pp).",
                        c_entry.label,
                        rows[1].label,
                        rows[0].label,
                        val_s,
                        dp.unwrap_or(0.0) * 100.0
                    )
                };
                portfolio_effects_by_col.push(ComparisonMatrixDiff {
                    key: format!("col_{ci}"),
                    label: if lang == "ja" {
                        format!(
                            "{}での変更効果（{} − {}）",
                            c_entry.label, rows[1].label, rows[0].label
                        )
                    } else {
                        format!("{} effect under {}", rows[1].label, c_entry.label)
                    },
                    from_run_id: Some(a.run_id.clone()),
                    to_run_id: Some(b.run_id.clone()),
                    delta_pct: dp,
                    delta_reporting: dr,
                    available: true,
                    explanation,
                    driver_summary: None,
                });
            }
            _ => {
                let explanation = if lang == "ja" {
                    format!(
                        "{}の下での対応するポートフォリオ変更ケースが未計算のため比較できません。",
                        c_entry.label
                    )
                } else {
                    format!(
                        "Unavailable: missing matched case for {} under {}.",
                        rows[1].label, c_entry.label
                    )
                };
                portfolio_effects_by_col.push(ComparisonMatrixDiff {
                    key: format!("col_{ci}"),
                    label: if lang == "ja" {
                        format!("{}での変更効果（未計算）", c_entry.label)
                    } else {
                        format!("{} effect under {} (missing)", rows[1].label, c_entry.label)
                    },
                    from_run_id: base_r.map(|r| r.run_id.clone()),
                    to_run_id: targ_r.map(|r| r.run_id.clone()),
                    delta_pct: None,
                    delta_reporting: None,
                    available: false,
                    explanation,
                    driver_summary: None,
                });
            }
        }
    }

    // Shock change effect (Col 1 - Col 0) under each portfolio row
    let mut shock_effects_by_row = Vec::new();
    for (ri, r_entry) in rows.iter().enumerate() {
        let base_r = grid.get(&(ri, 0)).copied();
        let targ_r = grid.get(&(ri, 1)).copied();
        match (base_r, targ_r) {
            (Some(a), Some(b)) => {
                let pa = run_total_pnl(a);
                let pb = run_total_pnl(b);
                let ra = pa.zip(run_nav_in_ccy(a, ccy)).map(|(p, n)| p * n);
                let rb = pb.zip(run_nav_in_ccy(b, ccy)).map(|(p, n)| p * n);
                let dp = pa.zip(pb).map(|(x, y)| y - x);
                let dr = ra.zip(rb).map(|(x, y)| y - x);
                let val_s = dr
                    .map(|v| format_signed_money(v, ccy))
                    .or_else(|| dp.map(|v| format!("{:+.4} pp", v * 100.0)))
                    .unwrap_or_else(|| "—".to_string());
                let explanation = if lang == "ja" {
                    format!(
                        "{}に対するショック変更効果は {}（{:+.4} pp）です。",
                        r_entry.label,
                        val_s,
                        dp.unwrap_or(0.0) * 100.0
                    )
                } else {
                    format!(
                        "Shock change effect on {} is {} ({:+.4} pp).",
                        r_entry.label,
                        val_s,
                        dp.unwrap_or(0.0) * 100.0
                    )
                };
                shock_effects_by_row.push(ComparisonMatrixDiff {
                    key: format!("row_{ri}"),
                    label: if lang == "ja" {
                        format!("{}でのショック変化", r_entry.label)
                    } else {
                        format!("Shock change on {}", r_entry.label)
                    },
                    from_run_id: Some(a.run_id.clone()),
                    to_run_id: Some(b.run_id.clone()),
                    delta_pct: dp,
                    delta_reporting: dr,
                    available: true,
                    explanation,
                    driver_summary: None,
                });
            }
            _ => {
                let explanation = if lang == "ja" {
                    format!(
                        "{}に対する変更後ショックのケースが未計算です。",
                        r_entry.label
                    )
                } else {
                    format!(
                        "Unavailable: missing edited-shock case for {}.",
                        r_entry.label
                    )
                };
                shock_effects_by_row.push(ComparisonMatrixDiff {
                    key: format!("row_{ri}"),
                    label: if lang == "ja" {
                        format!("{}でのショック変化（未計算）", r_entry.label)
                    } else {
                        format!("Shock change on {} (missing)", r_entry.label)
                    },
                    from_run_id: base_r.map(|r| r.run_id.clone()),
                    to_run_id: targ_r.map(|r| r.run_id.clone()),
                    delta_pct: None,
                    delta_reporting: None,
                    available: false,
                    explanation,
                    driver_summary: None,
                });
            }
        }
    }

    // Exact 2×2 interaction `(D - B) - (C - A)` when all 4 top-left cells exist
    let interaction = match (
        grid.get(&(0, 0)).copied(),
        grid.get(&(0, 1)).copied(),
        grid.get(&(1, 0)).copied(),
        grid.get(&(1, 1)).copied(),
    ) {
        (Some(a), Some(b), Some(c), Some(d)) => {
            let pa = run_total_pnl(a)?;
            let pb = run_total_pnl(b)?;
            let pc = run_total_pnl(c)?;
            let pd = run_total_pnl(d)?;
            let trim0_pct = pc - pa;
            let trim1_pct = pd - pb;
            let shock0_pct = pb - pa;
            let shock1_pct = pd - pc;
            let inter_pct = trim1_pct - trim0_pct;
            let combined_pct = pd - pa;

            let ra = run_nav_in_ccy(a, ccy).map(|n| pa * n);
            let rb = run_nav_in_ccy(b, ccy).map(|n| pb * n);
            let rc = run_nav_in_ccy(c, ccy).map(|n| pc * n);
            let rd = run_nav_in_ccy(d, ccy).map(|n| pd * n);

            let trim0_rep = ra.zip(rc).map(|(x, y)| y - x);
            let trim1_rep = rb.zip(rd).map(|(x, y)| y - x);
            let shock0_rep = ra.zip(rb).map(|(x, y)| y - x);
            let shock1_rep = rc.zip(rd).map(|(x, y)| y - x);
            let inter_rep = trim0_rep.zip(trim1_rep).map(|(t0, t1)| t1 - t0);
            let combined_rep = ra.zip(rd).map(|(x, y)| y - x);

            // Identify the primary trimmed/modified holding to explain WHY the interaction occurred
            let mut key_tk: Option<(String, f64)> = None;
            for (tk, &wa) in &a.holdings_weights {
                if is_usd_cash_ticker(tk) || tk.to_ascii_uppercase().starts_with("CASH-") {
                    continue;
                }
                let wc = c.holdings_weights.get(tk).copied().unwrap_or(0.0);
                let dw = (wc - wa).abs();
                if dw > 1e-6 && key_tk.as_ref().map(|(_, best)| dw > *best).unwrap_or(true) {
                    key_tk = Some((tk.clone(), dw));
                }
            }
            let by_a = run_by_ticker_total(a);
            let by_b = run_by_ticker_total(b);
            let (kt_name, kt_c0_pct, kt_c0_rep, kt_c1_pct, kt_c1_rep) =
                if let Some((tk, _)) = key_tk {
                    let v0 = by_a.get(&tk).copied();
                    let v1 = by_b.get(&tk).copied();
                    let r0 = v0.zip(run_nav_in_ccy(a, ccy)).map(|(v, n)| v * n);
                    let r1 = v1.zip(run_nav_in_ccy(b, ccy)).map(|(v, n)| v * n);
                    (Some(tk), v0, r0, v1, r1)
                } else {
                    (None, None, None, None, None)
                };

            let inter_s = inter_rep
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", inter_pct * 100.0));
            let abs_inter_s = inter_rep
                .map(|v| format_money(v.abs(), ccy))
                .unwrap_or_else(|| format!("{:.4} pp", inter_pct.abs() * 100.0));
            let t0_s = trim0_rep
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", trim0_pct * 100.0));
            let t1_s = trim1_rep
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.4} pp", trim1_pct * 100.0));

            let explanation_markdown = if let (Some(tk), Some(c0r), Some(c1r)) =
                (&kt_name, kt_c0_rep, kt_c1_rep)
            {
                let c0_s = format_signed_money(c0r, ccy);
                let c1_s = format_signed_money(c1r, ccy);
                let tk_diff_s = format_signed_money(c1r - c0r, ccy);
                if lang == "ja" {
                    format!(
                        "**交互作用（{inter_s} / {:+.4} pp）:** 変更後のショック前提では `{tk}` の損失自体が小さく（{c0_s} → {c1_s}、差 {tk_diff_s}）なったため、同じ割合を削減しても回避できる損失が {abs_inter_s} 少なくなりました（元の前提: {t0_s}、変更後の前提: {t1_s}）。※仮説シナリオ上の試算であり、将来の運用成果を予測するものではありません。",
                        inter_pct * 100.0
                    )
                } else {
                    format!(
                        "**Interaction ({inter_s} / {:+.4} pp):** `{tk}`'s modeled loss was smaller under the edited shocks ({c0_s} vs {c1_s}, a {tk_diff_s} difference), so removing the same fraction avoided {abs_inter_s} less loss ({t0_s} under original shocks vs {t1_s} under edited shocks). *Hypothetical modeled scenario comparison; not a forecast.*",
                        inter_pct * 100.0
                    )
                }
            } else if lang == "ja" {
                format!(
                    "**交互作用（{inter_s} / {:+.4} pp）:** 元の前提での変更効果（{t0_s}）と変更後の前提での変更効果（{t1_s}）の差です。※仮説シナリオ上の試算です。",
                    inter_pct * 100.0
                )
            } else {
                format!(
                    "**Interaction ({inter_s} / {:+.4} pp):** Difference between the portfolio change under edited shocks ({t1_s}) versus original shocks ({t0_s}). *Hypothetical scenario comparison.*",
                    inter_pct * 100.0
                )
            };

            Some(ComparisonInteractionDetail {
                delta_pct: inter_pct,
                delta_reporting: inter_rep,
                trim_under_col0_pct: trim0_pct,
                trim_under_col0_reporting: trim0_rep,
                trim_under_col1_pct: trim1_pct,
                trim_under_col1_reporting: trim1_rep,
                shock_under_row0_pct: shock0_pct,
                shock_under_row0_reporting: shock0_rep,
                shock_under_row1_pct: shock1_pct,
                shock_under_row1_reporting: shock1_rep,
                combined_pct,
                combined_reporting: combined_rep,
                key_ticker: kt_name,
                key_ticker_col0_pct: kt_c0_pct,
                key_ticker_col0_reporting: kt_c0_rep,
                key_ticker_col1_pct: kt_c1_pct,
                key_ticker_col1_reporting: kt_c1_rep,
                explanation_markdown,
            })
        }
        _ => None,
    };

    Some(ComparisonMatrixView {
        row_dimension_label: if lang == "ja" {
            "ポートフォリオ構成".to_string()
        } else {
            "Portfolio Version".to_string()
        },
        col_dimension_label: if lang == "ja" {
            "市場ショック前提".to_string()
        } else {
            "Market Assumptions".to_string()
        },
        rows,
        cols,
        cells,
        portfolio_effects_by_col,
        shock_effects_by_row,
        interaction,
        comparability_warnings,
        confounding_warnings,
        missing_cells_count,
    })
}

fn format_position_diff_summary(base: &AnalysisRunRecord, target: &AnalysisRunRecord) -> String {
    let mut keys: Vec<String> = base
        .holdings_weights
        .keys()
        .chain(target.holdings_weights.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    let mut parts = Vec::new();
    for k in keys {
        let wa = base.holdings_weights.get(&k).copied().unwrap_or(0.0);
        let wb = target.holdings_weights.get(&k).copied().unwrap_or(0.0);
        if (wb - wa).abs() > 1e-6 {
            parts.push(format!("{k}: {:.1}% → {:.1}%", wa * 100.0, wb * 100.0));
        }
    }
    if parts.is_empty() {
        "Identical holdings".to_string()
    } else {
        parts.join(", ")
    }
}

/// Format a crisp direct-answer headline + compact Portfolio × Market-Assumptions matrix and
/// ranked table in EN or JA, placed directly above pairwise drill-down details.
pub fn build_multi_case_headline_markdown(
    matrix: Option<&ComparisonMatrixView>,
    ranking: Option<&ComparisonRankingSummary>,
    comparison_mode: &str,
    asks_why_interaction: bool,
    ccy: &str,
    lang: &str,
) -> String {
    let mut md = String::new();

    if asks_why_interaction {
        if let Some(inter) = matrix.and_then(|m| m.interaction.as_ref()) {
            md.push_str(&inter.explanation_markdown);
            md.push_str("\n\n");
        }
    }

    if comparison_mode == "matrix_2x2" {
        if let Some(m) = matrix {
            if let Some(inter) = &m.interaction {
                let t0_abs = inter
                    .trim_under_col0_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| {
                        format!("{:.4} pp", inter.trim_under_col0_pct.abs() * 100.0)
                    });
                let t1_abs = inter
                    .trim_under_col1_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| {
                        format!("{:.4} pp", inter.trim_under_col1_pct.abs() * 100.0)
                    });
                let inter_abs = inter
                    .delta_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| format!("{:.4} pp", inter.delta_pct.abs() * 100.0));
                let comb_abs = inter
                    .combined_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| format!("{:.4} pp", inter.combined_pct.abs() * 100.0));
                let s0_abs = inter
                    .shock_under_row0_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| {
                        format!("{:.4} pp", inter.shock_under_row0_pct.abs() * 100.0)
                    });
                let s1_abs = inter
                    .shock_under_row1_reporting
                    .map(|v| format_money(v.abs(), ccy))
                    .unwrap_or_else(|| {
                        format!("{:.4} pp", inter.shock_under_row1_pct.abs() * 100.0)
                    });
                let less_or_more_en = if inter.delta_pct < 0.0 {
                    "less"
                } else {
                    "more"
                };
                let less_or_more_ja = if inter.delta_pct < 0.0 {
                    "小さく"
                } else {
                    "大きく"
                };

                if lang == "ja" {
                    md.push_str(&format!(
                        "**マッチ比較の結論（{ccy}・既存4ケースのみ）:** ポートフォリオ変更（{}）は**元の前提で {t0_abs}**、**変更後の前提で {t1_abs}** 損失を減らしました（変更後の前提では効果が **{inter_abs}** {less_or_more_ja}なりました）。\n",
                        m.rows[1].label
                    ));
                    md.push_str(&format!(
                        "- **ショック前提変更の単独効果:** {} で **{s0_abs}**、{} で **{s1_abs}** 改善。\n",
                        m.rows[0].label, m.rows[1].label
                    ));
                    md.push_str(&format!(
                        "- **複合効果（A → D、別指標）:** **{comb_abs}**（配分効果 {t0_abs} + ショック効果 {s0_abs} + 交互作用 {}）。\n\n",
                        inter
                            .delta_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format!("{:+.4} pp", inter.delta_pct * 100.0))
                    ));
                } else {
                    md.push_str(&format!(
                        "**Matched Comparison ({ccy} · existing 4 cases only):** {} helped by **{t0_abs}** under original shocks and **{t1_abs}** under edited shocks — **{inter_abs} {less_or_more_en}** under the edited shocks.\n",
                        m.rows[1].label
                    ));
                    md.push_str(&format!(
                        "- **Shock change effect (separate):** helped by **{s0_abs}** on {} and **{s1_abs}** on {}.\n",
                        m.rows[0].label, m.rows[1].label
                    ));
                    md.push_str(&format!(
                        "- **Combined change (A → D, separate result):** **{comb_abs}** (allocation {t0_abs} + shock {s0_abs} + interaction {}).\n\n",
                        inter
                            .delta_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format!("{:+.4} pp", inter.delta_pct * 100.0))
                    ));
                }
                if !asks_why_interaction {
                    md.push_str(&inter.explanation_markdown);
                    md.push_str("\n\n");
                }
            } else {
                // Partial matrix (e.g. D is missing!)
                if lang == "ja" {
                    md.push_str(&format!(
                        "**部分マッチ比較（{ccy}・未計算セル {} 件）:** 利用可能な組み合わせのみ比較しています。\n",
                        m.missing_cells_count
                    ));
                } else {
                    md.push_str(&format!(
                        "**Partial Matched Comparison ({ccy} · {} missing cell(s)):** Showing available matched pairs and marking missing combinations unavailable.\n",
                        m.missing_cells_count
                    ));
                }
                for pe in &m.portfolio_effects_by_col {
                    md.push_str(&format!("- {}\n", pe.explanation));
                }
                for cell in &m.cells {
                    if let Some(offer) = &cell.missing_offer {
                        if lang == "ja" {
                            md.push_str(&format!(
                                "- **未計算ケースの実行提案（$0）:** `{}`（ショック親 `{}`・差分 `{}`・ロック維持 `{}`・基準日 `{}`）\n",
                                offer.label,
                                offer.parent_run_id,
                                offer.position_diff_summary,
                                if offer.preserved_locks.is_empty() {
                                    "なし".to_string()
                                } else {
                                    offer.preserved_locks.join(", ")
                                },
                                offer.effective_date.as_deref().unwrap_or("—"),
                            ));
                        } else {
                            md.push_str(&format!(
                                "- **Run the missing case ($0):** `{}` — parent `{}`, position diff `{}`, preserved locks `[{}]`, date `{}`.\n",
                                offer.label,
                                offer.parent_run_id,
                                offer.position_diff_summary,
                                offer.preserved_locks.join(", "),
                                offer.effective_date.as_deref().unwrap_or("—"),
                            ));
                        }
                    }
                }
                md.push('\n');
            }

            // Compact Portfolio × Market Assumptions matrix markdown table
            md.push_str(&format!(
                "| {} | {} | {} |\n| --- | ---: | ---: |\n",
                m.row_dimension_label,
                m.cols.first().map(|c| c.label.as_str()).unwrap_or("Col 1"),
                m.cols.get(1).map(|c| c.label.as_str()).unwrap_or("Col 2"),
            ));
            for (ri, r_entry) in m.rows.iter().enumerate() {
                let fmt_cell = |ci: usize| -> String {
                    m.cells
                        .iter()
                        .find(|c| c.row_idx == ri && c.col_idx == ci)
                        .map(|c| {
                            if c.status == "missing" {
                                if lang == "ja" {
                                    "未計算".to_string()
                                } else {
                                    "Missing".to_string()
                                }
                            } else if let Some(rep) = c.pnl_reporting {
                                format!(
                                    "{} ({:+.2}%)",
                                    format_signed_money(rep, ccy),
                                    c.pnl_pct.unwrap_or(0.0) * 100.0
                                )
                            } else if let Some(pct) = c.pnl_pct {
                                format!("{:+.2}%", pct * 100.0)
                            } else {
                                "—".to_string()
                            }
                        })
                        .unwrap_or_else(|| "—".to_string())
                };
                md.push_str(&format!(
                    "| {} | {} | {} |\n",
                    r_entry.label,
                    fmt_cell(0),
                    fmt_cell(1)
                ));
            }
            md.push('\n');
        }
    }

    if let Some(rk) = ranking {
        if comparison_mode == "multi_case" || comparison_mode == "matrix_2x2" {
            let lead_s = rk
                .lead_over_runner_up_reporting
                .map(|v| format_money(v.abs(), ccy))
                .or_else(|| {
                    rk.lead_over_runner_up_pct
                        .map(|v| format!("{:.4} pp", v.abs() * 100.0))
                })
                .unwrap_or_else(|| "0".to_string());
            let winner_row = &rk.rows[0];
            let winner_is_gain = winner_row.pnl_pct.unwrap_or(0.0) > 1e-9;
            let winner_val_s = winner_row
                .pnl_reporting
                .map(|v| format_signed_money(v, ccy))
                .unwrap_or_else(|| format!("{:+.2}%", winner_row.pnl_pct.unwrap_or(0.0) * 100.0));

            if rk.has_tie_for_first {
                if lang == "ja" {
                    md.push_str(&format!(
                        "**ランキング（同率1位 · {ccy}）:** {} 件が {winner_val_s} で同率1位です。\n",
                        rk.tied_winner_ids.len()
                    ));
                } else {
                    md.push_str(&format!(
                        "**Case Ranking (Tie for 1st · {ccy}):** {} cases are tied at {winner_val_s}.\n",
                        rk.tied_winner_ids.len()
                    ));
                }
            } else if let Some(ru_lbl) = &rk.runner_up_label {
                let ru_row = rk.rows.get(1);
                let ru_val_s = ru_row
                    .and_then(|r| r.pnl_reporting)
                    .map(|v| format_signed_money(v, ccy))
                    .unwrap_or_else(|| {
                        format!(
                            "{:+.2}%",
                            ru_row.and_then(|r| r.pnl_pct).unwrap_or(0.0) * 100.0
                        )
                    });
                if lang == "ja" {
                    let metric_ja = if winner_is_gain {
                        "最も高いプラス損益"
                    } else {
                        "損失が最も小さいケース"
                    };
                    md.push_str(&format!(
                        "**{metric_ja}（{ccy}・全{}ケース）:** **{}**（{winner_val_s}）が2位の **{}**（{ru_val_s}）を **{lead_s}** 上回りました。{}\n",
                        rk.case_count,
                        rk.winner_label,
                        ru_lbl,
                        rk.winner_vs_runner_up_diff_summary
                    ));
                } else {
                    let metric_en = if winner_is_gain {
                        "Largest gain"
                    } else {
                        "Smallest loss"
                    };
                    md.push_str(&format!(
                        "**{metric_en} ({ccy} · {} cases):** **{}** ({winner_val_s}) leads runner-up **{}** ({ru_val_s}) by **{lead_s}**. {}\n",
                        rk.case_count,
                        rk.winner_label,
                        ru_lbl,
                        rk.winner_vs_runner_up_diff_summary
                    ));
                }
            }
            md.push('\n');
        }
    }

    md
}
