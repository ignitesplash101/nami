//! Phase 76 & 77: Multi-case ranking, permutation-invariant R×C (up to 6 cases: 2×2, 2×3,
//! 3×2, sparse) Portfolio × Market-Assumptions matched comparison matrix, cross-market
//! portfolio summary & maximum regret, optional user-defined protection/upside threshold
//! evaluation, multi-pair interaction attribution, and zero-cost missing-cell offers.
//!
//! All grouping and matching runs strictly on normalized holdings weights and economic factor
//! shock vectors — never on mutable labels or run creation order — so every permutation of
//! inputs (all 24 for 4 cases, all 720 for 6 cases) yields identical economic comparisons
//! while honoring explicit user baselines and preserving click order independently.

use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisOperationKind, AnalysisRunRecord, ComparisonAxisEntry, ComparisonCaseRankRow,
    ComparisonInteractionDetail, ComparisonMatrixCell, ComparisonMatrixDiff, ComparisonMatrixView,
    ComparisonRankingSummary, ComparisonThresholdCheck, ComparisonThresholdEvaluation,
    ComparisonThresholdRule, ConflictingDuplicateCell, MissingCaseOffer,
    PortfolioCrossMarketSummary, ThresholdRuleChangeSummary, ThresholdRuleMutation,
};
use nami_core::portfolio::is_usd_cash_ticker;
use nami_core::universe::is_relativized_equity_factor;
use serde_json::Value;

use crate::format::{format_factor_val, format_money, format_signed_money, translate_run_amount};
use nami_core::errors::NamiError;

pub fn run_total_pnl(run: &AnalysisRunRecord) -> Option<f64> {
    run.payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

pub fn run_by_ticker_total(run: &AnalysisRunRecord) -> IndexMap<String, f64> {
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

pub fn run_nav_in_ccy(run: &AnalysisRunRecord, ccy: &str) -> Option<f64> {
    run.nav_reporting
        .filter(|n| n.is_finite() && *n > 0.0)
        .and_then(|n| translate_run_amount(run, n, ccy).map(|(v, _, _)| v))
}

/// Extract explicit one-time hypothetical execution fee embedded in `sizing_provenance`,
/// converted into display currency `ccy` via the run's pinned FX snapshot.
/// Returns `Some(0.0)` when the run carries no explicit fee, `Some(converted_fee)` when
/// pinned FX succeeds, and `None` (fail closed) when a nonzero fee cannot be converted into `ccy`.
pub fn try_run_explicit_fee_in_ccy(run: &AnalysisRunRecord, ccy: &str) -> Option<f64> {
    let Some(prov) = run.sizing_provenance() else {
        return Some(0.0);
    };
    let Some(fs) = prov.fee_summary else {
        return Some(0.0);
    };
    if !fs.total_fee_reporting.is_finite() || fs.total_fee_reporting <= 1e-12 {
        return Some(0.0);
    }
    let fee_ccy = if fs.currency.trim().is_empty() {
        if prov.currency.trim().is_empty() {
            run.reporting_currency.as_str()
        } else {
            prov.currency.as_str()
        }
    } else {
        fs.currency.as_str()
    };
    convert_amount_via_run_fx(run, fs.total_fee_reporting, fee_ccy, ccy)
}

/// Net scenario P&L (percentage of common initial wealth & display-currency amount), deducting
/// any explicit execution fee ONCE per mutually exclusive scenario on the unchanged opening NAV basis.
/// Fails closed `(None, None)` if a nonzero explicit fee cannot be converted into `ccy` via pinned FX.
pub fn run_net_pnl_pct_and_rep(run: &AnalysisRunRecord, ccy: &str) -> (Option<f64>, Option<f64>) {
    let gross_pct = run_total_pnl(run);
    let nav = run_nav_in_ccy(run, ccy);
    let Some(fee) = try_run_explicit_fee_in_ccy(run, ccy) else {
        return (None, None);
    };
    if fee <= 1e-12 {
        let rep = gross_pct.zip(nav).map(|(p, n)| p * n);
        return (gross_pct, rep);
    }
    let net_rep = gross_pct.zip(nav).map(|(p, n)| p * n - fee);
    let net_pct = match (gross_pct, nav) {
        (Some(p), Some(n)) if n > 0.0 => Some(p - (fee / n)),
        (Some(p), _) => Some(p),
        _ => None,
    };
    (net_pct, net_rep)
}

/// Convert an amount denominated in `from_ccy` into `to_ccy` using the pinned FX snapshot
/// on the reference run so economic thresholds stay invariant across currency switches.
pub fn convert_amount_via_run_fx(
    run: &AnalysisRunRecord,
    amount: f64,
    from_ccy: &str,
    to_ccy: &str,
) -> Option<f64> {
    let from_u = from_ccy.trim().to_ascii_uppercase();
    let to_u = to_ccy.trim().to_ascii_uppercase();
    if from_u == to_u {
        return Some(amount);
    }
    // `translate_run_amount(run, 1.0, c)` gives `units of c per 1 unit of run.reporting_currency`.
    let from_per_run = translate_run_amount(run, 1.0, &from_u).map(|(v, _, _)| v)?;
    let to_per_run = translate_run_amount(run, 1.0, &to_u).map(|(v, _, _)| v)?;
    if !from_per_run.is_finite()
        || from_per_run <= 0.0
        || !to_per_run.is_finite()
        || to_per_run <= 0.0
    {
        return None;
    }
    Some(amount * (to_per_run / from_per_run))
}

/// Canonical order-independent holdings signature (sorted non-zero weights rounded to 1e-7),
/// plus explicit account-plan/fee provenance when present so distinct fee schedules or account
/// splits with identical portfolio weights are never silently collapsed into one row.
pub fn canonical_portfolio_sig(run: &AnalysisRunRecord) -> String {
    let mut entries: Vec<(String, i64)> = run
        .holdings_weights
        .iter()
        .filter(|(_, &w)| w.abs() > 1e-8)
        .map(|(k, &w)| (k.trim().to_ascii_uppercase(), (w * 1e7).round() as i64))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut base = entries
        .into_iter()
        .map(|(k, w)| format!("{k}:{w}"))
        .collect::<Vec<_>>()
        .join("|");
    if let Some(prov) = run.sizing_provenance() {
        if let Some(ref apd) = prov.account_plan_digest {
            if !apd.is_empty() {
                base.push_str(&format!("#plan:{apd}"));
                return base;
            }
        }
        if let Some(ref fs) = prov.fee_summary {
            if fs.total_fee_reporting > 1e-9 || !prov.account_legs.is_empty() {
                base.push_str(&format!(
                    "#fee:{}:{:.4}",
                    fs.currency, fs.total_fee_reporting
                ));
            }
        }
    }
    base
}

/// True when `factor` is unset in `shocks` but still moves, because relativized equity factors
/// follow a shocked SPY until they are pinned (an explicit 0% is a pin).
pub fn unset_factor_follows_spy(shocks: &IndexMap<String, f64>, factor: &str) -> bool {
    !shocks.contains_key(factor)
        && is_relativized_equity_factor(factor)
        && shocks.get("SPY").is_some_and(|v| v.abs() > 1e-9)
}

/// True when the two shock maps give `factor` a different economic move.
pub fn factor_shock_differs(
    a: &IndexMap<String, f64>,
    b: &IndexMap<String, f64>,
    factor: &str,
) -> bool {
    let va = a.get(factor).copied().unwrap_or(0.0);
    let vb = b.get(factor).copied().unwrap_or(0.0);
    (va - vb).abs() > 1e-8
        || (a.contains_key(factor) && unset_factor_follows_spy(b, factor))
        || (b.contains_key(factor) && unset_factor_follows_spy(a, factor))
}

/// Canonical order-independent economic shock signature (sorted shocks rounded to 1e-7; zeros are
/// dropped unless they pin an equity factor that would otherwise follow SPY).
/// Ignores lock metadata and branch labels so lock-only differences map to the same shock column.
pub fn canonical_shock_sig(run: &AnalysisRunRecord) -> String {
    let spy_shocked = run.factor_shocks.get("SPY").is_some_and(|v| v.abs() > 1e-9);
    let mut entries: Vec<(String, i64)> = run
        .factor_shocks
        .iter()
        .filter(|(k, &v)| v.abs() > 1e-9 || (spy_shocked && is_relativized_equity_factor(k)))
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
    keys.into_iter().all(|k| !factor_shock_differs(a, b, &k))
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

fn count_differing_shocks(a: &IndexMap<String, f64>, b: &IndexMap<String, f64>) -> usize {
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| factor_shock_differs(a, b, k))
        .count()
}

fn shock_column_regime_sign(runs_in_col: &[&AnalysisRunRecord]) -> i8 {
    // Prefer actual modeled P&L sign across present cells; fall back to SPY/ACWI equity shock sign.
    let pnls: Vec<f64> = runs_in_col
        .iter()
        .filter_map(|r| run_total_pnl(r))
        .collect();
    if !pnls.is_empty() {
        let mean = pnls.iter().sum::<f64>() / pnls.len() as f64;
        if mean < -1e-9 {
            return -1;
        }
        if mean > 1e-9 {
            return 1;
        }
        return 0;
    }
    if let Some(r) = runs_in_col.first() {
        let eq = r
            .factor_shocks
            .get("SPY")
            .or_else(|| r.factor_shocks.get("ACWI"))
            .copied()
            .unwrap_or(0.0);
        if eq < -1e-9 {
            return -1;
        }
        if eq > 1e-9 {
            return 1;
        }
    }
    0
}

fn classify_market_regime(base_pnl: Option<f64>, targ_pnl: Option<f64>) -> &'static str {
    match (base_pnl, targ_pnl) {
        (Some(a), Some(b)) => {
            if a < -1e-9 && b < -1e-9 {
                "loss"
            } else if a > 1e-9 && b > 1e-9 {
                "gain"
            } else if (a < -1e-9 && b > 1e-9) || (a > 1e-9 && b < -1e-9) {
                "zero_crossing"
            } else {
                "flat"
            }
        }
        _ => "unknown",
    }
}

fn classify_delta_direction(delta_pct: Option<f64>) -> &'static str {
    match delta_pct {
        None => "unavailable",
        Some(d) if d > 1e-9 => "improved",
        Some(d) if d < -1e-9 => "worsened",
        Some(_) => "unchanged",
    }
}

fn clean_zero(v: f64) -> f64 {
    if v.abs() <= 1e-12 {
        0.0
    } else {
        v
    }
}

fn format_signed_pp(v_frac: f64) -> String {
    let pp = clean_zero(v_frac * 100.0);
    if pp.abs() < 0.00005 {
        "0.0000 pp".to_string()
    } else {
        format!("{pp:+.4} pp")
    }
}

fn format_signed_pct(v_frac: f64) -> String {
    let p = clean_zero(v_frac * 100.0);
    if p.abs() < 0.005 {
        "0.00%".to_string()
    } else {
        format!("{p:+.2}%")
    }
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
    let non_cash_adds: Vec<&(String, f64, f64)> = diffs
        .iter()
        .filter(|(k, wa, wb)| {
            !is_usd_cash_ticker(k) && !k.to_ascii_uppercase().starts_with("CASH-") && *wb > *wa
        })
        .collect();
    let cash_adds: Vec<&(String, f64, f64)> = diffs
        .iter()
        .filter(|(k, wa, wb)| {
            (is_usd_cash_ticker(k) || k.to_ascii_uppercase().starts_with("CASH-")) && *wb > *wa
        })
        .collect();

    if non_cash_trims.len() == 1 && non_cash_adds.is_empty() {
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

/// Canonical market-assumption column label derived strictly from the shock vector
/// (distinct across arbitrary 2-, 3-, or N-column grids, never binary original/edited!).
fn describe_shock_col(
    ref_run: &AnalysisRunRecord,
    col_runs: &[&AnalysisRunRecord],
    is_reference: bool,
    col_idx: usize,
    lang: &str,
) -> String {
    let col_run = col_runs[0];
    if is_reference {
        return if lang == "ja" {
            "元のショック前提".to_string()
        } else {
            "Original shocks".to_string()
        };
    }
    let regime_sign = shock_column_regime_sign(col_runs);
    let ref_sign = shock_column_regime_sign(&[ref_run]);

    let mut changed: Vec<(String, f64)> = Vec::new();
    let mut keys: Vec<String> = ref_run
        .factor_shocks
        .keys()
        .chain(col_run.factor_shocks.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    for fk in keys {
        if factor_shock_differs(&ref_run.factor_shocks, &col_run.factor_shocks, &fk) {
            let b = col_run.factor_shocks.get(&fk).copied().unwrap_or(0.0);
            changed.push((fk, b));
        }
    }
    if changed.is_empty() {
        return if lang == "ja" {
            format!("市場前提 {}", col_idx + 1)
        } else {
            format!("Market set {}", col_idx + 1)
        };
    }
    // Opposite-sign rally/rebound market (e.g. SPY +5%, XLK +9%) gets a clear Rebound caption
    if regime_sign > 0 && ref_sign <= 0 {
        let mut highlights = Vec::new();
        for pref in ["SPY", "XLK", "ACWI", "QQQ"] {
            if let Some(&v) = col_run.factor_shocks.get(pref) {
                if v.abs() > 1e-8 {
                    highlights.push(format!("{pref} {}", format_factor_val(pref, v)));
                }
            }
            if highlights.len() >= 2 {
                break;
            }
        }
        if highlights.is_empty() {
            highlights = changed
                .iter()
                .take(2)
                .map(|(fk, b)| format!("{fk} {}", format_factor_val(fk, *b)))
                .collect();
        }
        let s = highlights.join(", ");
        return if lang == "ja" {
            format!("反発シナリオ（{s}）")
        } else {
            format!("Rebound ({s})")
        };
    }
    if regime_sign < 0 && ref_sign > 0 {
        let mut highlights = Vec::new();
        for pref in ["SPY", "XLK", "ACWI"] {
            if let Some(&v) = col_run.factor_shocks.get(pref) {
                if v.abs() > 1e-8 {
                    highlights.push(format!("{pref} {}", format_factor_val(pref, v)));
                }
            }
            if highlights.len() >= 2 {
                break;
            }
        }
        if highlights.is_empty() {
            highlights = changed
                .iter()
                .take(2)
                .map(|(fk, b)| format!("{fk} {}", format_factor_val(fk, *b)))
                .collect();
        }
        let s = highlights.join(", ");
        return if lang == "ja" {
            format!("下落シナリオ（{s}）")
        } else {
            format!("Sell-off ({s})")
        };
    }
    let short_summary = changed
        .into_iter()
        .take(2)
        .map(|(fk, b)| format!("{fk} {}", format_factor_val(&fk, b)))
        .collect::<Vec<_>>()
        .join(", ");
    if lang == "ja" {
        format!("変更後ショック（{short_summary}）")
    } else {
        format!("Edited shocks ({short_summary})")
    }
}

/// Build short, distinguishable captions for every run across arbitrary R×C grids so
/// identically named branches under 2, 3, or more markets stay 100% unique and unambiguous.
pub fn build_distinguishable_labels(
    runs: &[AnalysisRunRecord],
    lang: &str,
) -> IndexMap<String, String> {
    build_distinguishable_labels_with_ref(runs, None, lang)
}

pub fn build_distinguishable_labels_with_ref(
    runs: &[AnalysisRunRecord],
    explicit_reference_run_id: Option<&str>,
    lang: &str,
) -> IndexMap<String, String> {
    let (row_sigs, col_sigs, row_labels, col_labels) =
        resolve_canonical_axes(runs, explicit_reference_run_id, lang);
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
            let short_col = if col_sigs.len() == 2 {
                if col_sigs.first().map(|s| s == &ssig).unwrap_or(false) {
                    if lang == "ja" {
                        "元の前提".to_string()
                    } else {
                        "original shocks".to_string()
                    }
                } else if lang == "ja" {
                    "変更後の前提".to_string()
                } else {
                    "edited shocks".to_string()
                }
            } else {
                // 3+ distinct markets: ALWAYS use each market's distinct column label!
                c_lbl.clone()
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
/// Guarantees all 24 permutations of 4 cases AND all 720 permutations of 6 cases produce
/// identical row/col indices while honoring an optional explicit reference portfolio!
#[allow(clippy::type_complexity)]
fn resolve_canonical_axes(
    runs: &[AnalysisRunRecord],
    explicit_reference_run_id: Option<&str>,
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
    // Sort vectors inside each signature deterministically by `run_id` so sample selection
    // is 100% invariant to input slice order!
    for list in by_portfolio.values_mut() {
        list.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    }
    for list in by_shock.values_mut() {
        list.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    }

    let explicit_ref_psig = explicit_reference_run_id.and_then(|rid| {
        runs.iter()
            .find(|r| r.run_id == rid)
            .map(canonical_portfolio_sig)
    });
    let explicit_ref_ssig = explicit_reference_run_id.and_then(|rid| {
        runs.iter()
            .find(|r| r.run_id == rid)
            .map(canonical_shock_sig)
    });

    // Order portfolio rows deterministically:
    //   0. Explicit reference portfolio (if caller pinned one)
    //   1. Contains an Origin run first
    //   2. Lower cash-proceeds weight first (Full book before Trimmed before Full Exit)
    //   3. More non-cash holdings first
    //   4. Lexical signature tiebreaker
    let natural_row_order = |sa: &String, sb: &String| {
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
    };
    let mut row_sigs: Vec<String> = by_portfolio.keys().cloned().collect();
    row_sigs.sort_by(natural_row_order);
    // A pinned reference comes first, but captions keep describing the original book and market:
    // a trimmed portfolio chosen as the reference is still a trim, not the "Full book".
    let natural_row_sig = row_sigs.first().cloned();
    row_sigs.sort_by_key(|s| explicit_ref_psig.as_ref() != Some(s));

    // Determine anchor column first (explicit reference shock, else Origin shock, else most-negative regime)
    let natural_col_order = |sa: &String, sb: &String| {
        let ra = &by_shock[sa];
        let rb = &by_shock[sb];
        let orig_a = ra
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let orig_b = rb
            .iter()
            .any(|r| r.operation_kind == AnalysisOperationKind::Origin);
        let sign_a = shock_column_regime_sign(ra);
        let sign_b = shock_column_regime_sign(rb);
        let locks_a = ra.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
        let locks_b = rb.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
        orig_b
            .cmp(&orig_a)
            .then_with(|| sign_a.cmp(&sign_b))
            .then_with(|| locks_a.cmp(&locks_b))
            .then_with(|| sa.cmp(sb))
    };
    let mut col_sigs: Vec<String> = by_shock.keys().cloned().collect();
    col_sigs.sort_by(natural_col_order);
    let natural_col_sig = col_sigs.first().cloned();
    col_sigs.sort_by_key(|s| explicit_ref_ssig.as_ref() != Some(s));

    // With Col 0 anchored, order remaining columns deterministically:
    //   1. Same regime sign as Col 0 first (keeps sell-offs together before rebounds!)
    //   2. Fewer differing factors from Col 0 first (places Rates/FX edit right beside AI Capex Unwind!)
    //   3. Fewer locked factors
    //   4. Lexical signature tiebreaker
    if col_sigs.len() > 2 {
        let anchor_sig = col_sigs[0].clone();
        let anchor_run = by_shock[&anchor_sig][0];
        let anchor_sign = shock_column_regime_sign(&by_shock[&anchor_sig]);
        let rest = &mut col_sigs[1..];
        rest.sort_by(|sa, sb| {
            let ra = &by_shock[sa];
            let rb = &by_shock[sb];
            let sign_a = shock_column_regime_sign(ra);
            let sign_b = shock_column_regime_sign(rb);
            let same_a = sign_a == anchor_sign;
            let same_b = sign_b == anchor_sign;
            let diff_a = count_differing_shocks(&anchor_run.factor_shocks, &ra[0].factor_shocks);
            let diff_b = count_differing_shocks(&anchor_run.factor_shocks, &rb[0].factor_shocks);
            let locks_a = ra.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
            let locks_b = rb.iter().map(|r| r.locked_factors.len()).min().unwrap_or(0);
            same_b
                .cmp(&same_a)
                .then_with(|| sign_a.cmp(&sign_b))
                .then_with(|| diff_a.cmp(&diff_b))
                .then_with(|| locks_a.cmp(&locks_b))
                .then_with(|| sa.cmp(sb))
        });
    }

    let ref_row_run = natural_row_sig
        .as_ref()
        .and_then(|s| by_portfolio[s].first().copied());
    // Separately entered portfolios are different books, so neither is a version of the other's
    // "Full book"; each keeps its own name.
    let own_book = |sig: &String| {
        by_portfolio[sig]
            .iter()
            .find(|r| r.operation_kind == AnalysisOperationKind::Origin)
            .map(|r| r.scope_label.clone())
    };
    let mut book_names: Vec<String> = row_sigs.iter().filter_map(own_book).collect();
    book_names.sort();
    book_names.dedup();
    let several_books = book_names.len() > 1;
    let mut row_labels = IndexMap::new();
    let mut used_row_lbls: IndexMap<String, usize> = IndexMap::new();
    for sig in &row_sigs {
        let sample = by_portfolio[sig][0];
        let mut lbl = own_book(sig)
            .filter(|_| several_books)
            .or_else(|| {
                ref_row_run.map(|rr| {
                    describe_portfolio_row(rr, sample, Some(sig) == natural_row_sig.as_ref(), lang)
                })
            })
            .unwrap_or_else(|| sample.branch_label.clone());
        let count = used_row_lbls.entry(lbl.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            lbl = format!("{lbl} (#{})", *count);
        }
        row_labels.insert(sig.clone(), lbl);
    }

    let ref_col_run = natural_col_sig
        .as_ref()
        .and_then(|s| by_shock[s].first().copied());
    let mut col_labels = IndexMap::new();
    let mut used_col_lbls: IndexMap<String, usize> = IndexMap::new();
    for (idx, sig) in col_sigs.iter().enumerate() {
        let samples = &by_shock[sig];
        let mut lbl = ref_col_run
            .map(|rc| {
                describe_shock_col(
                    rc,
                    samples,
                    Some(sig) == natural_col_sig.as_ref(),
                    idx,
                    lang,
                )
            })
            .unwrap_or_else(|| samples[0].branch_label.clone());
        let count = used_col_lbls.entry(lbl.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            lbl = format!("{lbl} (#{})", *count);
        }
        col_labels.insert(sig.clone(), lbl);
    }

    (row_sigs, col_sigs, row_labels, col_labels)
}

/// Rank all requested runs strictly on the requested signed P&L metric while preserving click
/// order (`input_order_idx`), placing missing-P&L runs strictly LAST regardless of sort direction,
/// and explicitly flagging ties and winner-vs-runner-up differences.
pub fn build_ranking_summary(
    runs: &[AnalysisRunRecord],
    ccy: &str,
    sort_metric: &str,
    lang: &str,
) -> Option<ComparisonRankingSummary> {
    build_ranking_summary_with_ref(runs, None, ccy, sort_metric, lang)
}

pub fn build_ranking_summary_with_ref(
    runs: &[AnalysisRunRecord],
    explicit_reference_run_id: Option<&str>,
    ccy: &str,
    sort_metric: &str,
    lang: &str,
) -> Option<ComparisonRankingSummary> {
    if runs.len() < 2 {
        return None;
    }
    let labels = build_distinguishable_labels_with_ref(runs, explicit_reference_run_id, lang);
    let mut indexed: Vec<(usize, &AnalysisRunRecord, Option<f64>, Option<f64>)> = runs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let (pct, rep) = run_net_pnl_pct_and_rep(r, ccy);
            (i, r, pct, rep)
        })
        .collect();

    // Missing P&L ALWAYS sorts strictly LAST regardless of `sort_metric` (never ranks #1!).
    let largest_loss_first = sort_metric == "largest_loss";
    indexed.sort_by(|a, b| {
        let primary = match (a.2, b.2) {
            (Some(va), Some(vb)) => {
                if largest_loss_first {
                    va.total_cmp(&vb)
                } else {
                    vb.total_cmp(&va)
                }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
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
    let mut tied_winner_ids = if best_pct.is_some() {
        vec![indexed[0].1.run_id.clone()]
    } else {
        Vec::new()
    };

    for (pos, (orig_idx, r, pct, rep)) in indexed.iter().enumerate() {
        let is_tied = pos > 0
            && match (indexed[pos - 1].2, *pct) {
                (Some(prev), Some(cur)) => (cur - prev).abs() <= 1e-9,
                _ => false,
            };
        if pos > 0 && !is_tied {
            current_rank = pos + 1;
        }
        if current_rank == 1 && pos > 0 && pct.is_some() {
            tied_winner_ids.push(r.run_id.clone());
        }
        let gap_best_pct = match (best_pct, *pct) {
            (Some(b), Some(c)) => Some(clean_zero(c - b)),
            _ => None,
        };
        let gap_best_rep = match (best_rep, *rep) {
            (Some(b), Some(c)) => Some(clean_zero(c - b)),
            _ => None,
        };
        let gap_prev_pct = if pos > 0 {
            match (indexed[pos - 1].2, *pct) {
                (Some(p), Some(c)) => Some(clean_zero(c - p)),
                _ => None,
            }
        } else {
            best_pct.map(|_| 0.0)
        };
        let gap_prev_rep = if pos > 0 {
            match (indexed[pos - 1].3, *rep) {
                (Some(p), Some(c)) => Some(clean_zero(c - p)),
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

    let winner = indexed[0].1;
    let has_tie_for_first = tied_winner_ids.len() > 1;
    let runner_opt = indexed.iter().skip(1).find(|(_, r, pct, _)| {
        pct.is_some() && !tied_winner_ids.iter().any(|tid| tid == &r.run_id)
    });

    let (runner_id, runner_lbl, lead_pct, lead_rep, diff_summary) = if let (
        Some(w_pct),
        Some((_, ru, Some(ru_pct), ru_rep)),
    ) = (best_pct, runner_opt)
    {
        let l_pct = Some(clean_zero(w_pct - *ru_pct));
        let l_rep = best_rep.zip(*ru_rep).map(|(w, r2)| clean_zero(w - r2));
        let same_h = holdings_economically_equal(&winner.holdings_weights, &ru.holdings_weights);
        let same_s = shocks_economically_equal(&winner.factor_shocks, &ru.factor_shocks);
        let summary = match (same_h, same_s, lang == "ja") {
                (true, false, true) => {
                    "保有構成は同一で、市場ショック前提のみが異なります。".to_string()
                }
                (true, false, false) => {
                    "Holdings are identical; only market shock assumptions differ between #1 and #2."
                        .to_string()
                }
                (false, true, true) => {
                    "市場ショック前提は同一で、保有配分のみが異なります。".to_string()
                }
                (false, true, false) => {
                    "Market shock assumptions are identical; only portfolio allocation differs between #1 and #2."
                        .to_string()
                }
                (false, false, true) => {
                    "1位と2位の間では、保有配分と市場ショック前提の両方が異なります。".to_string()
                }
                (false, false, false) => {
                    "Both portfolio allocation and market shock assumptions differ between #1 and #2."
                        .to_string()
                }
                (true, true, true) => {
                    "1位と2位の保有配分・ショック前提は同一です。".to_string()
                }
                (true, true, false) => {
                    "Holdings and economic shock assumptions are identical between #1 and #2."
                        .to_string()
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
            l_pct,
            l_rep,
            summary,
        )
    } else if has_tie_for_first {
        let summary = if lang == "ja" {
            format!("{} 件のケースが同率1位です。", tied_winner_ids.len())
        } else {
            format!("{} cases are tied for first place.", tied_winner_ids.len())
        };
        (None, None, Some(0.0), best_rep.map(|_| 0.0), summary)
    } else {
        let summary = if lang == "ja" {
            "損益データが欠落しているため順位差を算出できません。".to_string()
        } else {
            "P&L is unavailable for one or more cases; ranking lead cannot be computed.".to_string()
        };
        (None, None, None, None, summary)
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

fn check_duplicate_conflicts(cell_runs: &[&AnalysisRunRecord], ccy: &str) -> Vec<String> {
    let mut reasons = Vec::new();
    let first = cell_runs[0];
    let (p0, _) = run_net_pnl_pct_and_rep(first, ccy);
    let n0 = run_nav_in_ccy(first, ccy);
    let fee0 = try_run_explicit_fee_in_ccy(first, ccy);
    for other in cell_runs.iter().skip(1) {
        let (p1, _) = run_net_pnl_pct_and_rep(other, ccy);
        let fee1 = try_run_explicit_fee_in_ccy(other, ccy);
        match (fee0, fee1) {
            (Some(f0), Some(f1)) if (f0 - f1).abs() > 1e-6 => {
                reasons.push(format!(
                    "Conflicting explicit execution fees ({} vs {})",
                    format_money(f0, ccy),
                    format_money(f1, ccy)
                ));
            }
            (Some(_), None) | (None, Some(_)) | (None, None) => {
                reasons.push(format!(
                    "Missing pinned FX rate to compare explicit execution fees in {ccy}"
                ));
            }
            _ => {}
        }
        match (p0, p1) {
            (Some(a), Some(b)) if (a - b).abs() > 1e-8 => {
                reasons.push(format!(
                    "Conflicting P&L ({:+.4}% vs {:+.4}%)",
                    a * 100.0,
                    b * 100.0
                ));
            }
            (Some(_), None) | (None, Some(_)) => {
                reasons.push("One duplicate has P&L while the other is missing P&L".to_string());
            }
            _ => {}
        }
        if let (Some(a), Some(b)) = (n0, run_nav_in_ccy(other, ccy)) {
            if (a - b).abs() > 1e-4_f64.max(a.abs() * 1e-6) {
                reasons.push("Conflicting pinned NAV".to_string());
            }
        }
        if first.effective_pricing_date != other.effective_pricing_date
            || first.effective_fx_date != other.effective_fx_date
            || first.effective_factor_date != other.effective_factor_date
        {
            reasons.push("Conflicting pricing, FX, or factor dates".to_string());
        }
        if first.horizon_label != other.horizon_label || first.model_version != other.model_version
        {
            reasons.push("Conflicting horizon or model version".to_string());
        }
    }
    reasons.sort();
    reasons.dedup();
    reasons
}

/// Optional metadata passed into threshold evaluation so limit diffs, preview vs saved state,
/// optimistic settings version, and Undo availability stay aligned across Web, HTTP, and MCP.
#[derive(Debug, Clone, Default)]
pub struct ThresholdEvalContext<'a> {
    pub limit_changes: &'a [ThresholdRuleChangeSummary],
    pub settings_version: u64,
    pub is_preview: bool,
    pub can_undo: bool,
}

fn canonical_rule_kind_family(kind: &str) -> &str {
    match kind {
        "min_savings" | "min_delta_vs_baseline" => "min_savings",
        "max_upside_cost" | "max_drag_vs_baseline" => "max_upside_cost",
        other => other,
    }
}

fn canonical_rule_comparator(kind: &str) -> &'static str {
    match kind {
        "max_upside_cost" | "max_drag_vs_baseline" | "max_regret" => "<=",
        _ => ">=",
    }
}

fn canonical_rule_metric(kind: &str) -> &'static str {
    match kind {
        "min_savings" | "min_delta_vs_baseline" => "signed_portfolio_effect",
        "max_upside_cost" | "max_drag_vs_baseline" => "upside_cost",
        "min_absolute_pnl" => "absolute_pnl",
        "max_regret" => "max_regret",
        _ => "signed_portfolio_effect",
    }
}

fn normalize_threshold_rule(
    mut rule: ComparisonThresholdRule,
    fallback_ccy: &str,
) -> std::result::Result<ComparisonThresholdRule, NamiError> {
    let kind = rule.kind.trim().to_ascii_lowercase();
    if !matches!(
        kind.as_str(),
        "min_savings"
            | "max_upside_cost"
            | "min_delta_vs_baseline"
            | "max_drag_vs_baseline"
            | "min_absolute_pnl"
            | "max_regret"
    ) {
        return Err(NamiError::Validation(format!(
            "Unsupported threshold rule kind '{}'.",
            rule.kind
        )));
    }
    if !rule.threshold_value.is_finite() {
        return Err(NamiError::Validation(format!(
            "Threshold value for '{}' must be a finite number.",
            rule.rule_id
        )));
    }
    // Zero is explicitly valid (e.g., 0 upside allowance); negative caps/floors for savings/cost/regret are invalid.
    if matches!(
        kind.as_str(),
        "min_savings" | "max_upside_cost" | "max_drag_vs_baseline" | "max_regret"
    ) && rule.threshold_value < 0.0
    {
        return Err(NamiError::Validation(format!(
            "Threshold value for '{}' cannot be negative (zero is permitted).",
            rule.rule_id
        )));
    }
    let unit = if rule.unit.trim().is_empty() {
        "reporting_money".to_string()
    } else {
        rule.unit.trim().to_string()
    };
    if !matches!(unit.as_str(), "reporting_money" | "pct_points" | "fraction") {
        return Err(NamiError::Validation(format!(
            "Unsupported threshold unit '{unit}'. Valid units: reporting_money, pct_points, fraction."
        )));
    }
    rule.kind = kind.clone();
    rule.unit = unit.clone();
    if rule.rule_id.trim().is_empty() {
        rule.rule_id = match (
            canonical_rule_kind_family(&kind),
            rule.market_role.as_deref(),
        ) {
            ("min_savings", Some("selloff") | None) => "selloff_protection".to_string(),
            ("max_upside_cost", Some("rebound") | None) => "rebound_upside_cap".to_string(),
            (fam, Some(role)) => format!("{fam}_{role}"),
            (fam, None) => fam.to_string(),
        };
    }
    if rule.label.trim().is_empty() {
        rule.label = match canonical_rule_kind_family(&kind) {
            "min_savings" => "Minimum sell-off loss avoided".to_string(),
            "max_upside_cost" => "Maximum rebound upside given up".to_string(),
            "max_regret" => "Maximum cross-market regret".to_string(),
            _ => "Minimum scenario P&L".to_string(),
        };
    }
    if unit == "reporting_money" && rule.currency.is_none() {
        rule.currency = Some(fallback_ccy.to_string());
    }
    if rule.comparator.is_none() {
        rule.comparator = Some(canonical_rule_comparator(&kind).to_string());
    }
    if rule.metric.is_none() {
        rule.metric = Some(canonical_rule_metric(&kind).to_string());
    }
    Ok(rule)
}

fn rules_match_identity(a: &ComparisonThresholdRule, b: &ComparisonThresholdRule) -> bool {
    if !a.rule_id.is_empty() && a.rule_id.eq_ignore_ascii_case(&b.rule_id) {
        return true;
    }
    let same_family = canonical_rule_kind_family(&a.kind) == canonical_rule_kind_family(&b.kind);
    let same_role = a.market_role == b.market_role
        && a.market_col_keys == b.market_col_keys
        && a.market_run_ids == b.market_run_ids
        && a.portfolio_row_key == b.portfolio_row_key;
    same_family && same_role
}

fn format_rule_limit_display(rule: &ComparisonThresholdRule, fallback_ccy: &str) -> String {
    let ccy = rule.currency.as_deref().unwrap_or(fallback_ccy);
    format_threshold_val(Some(rule.threshold_value), &rule.unit, ccy)
}

/// Apply an explicit limit mutation (`add`, `update`, `remove`, `clear_all`, `replace_all`, `undo`)
/// preserving every omitted rule and rejecting stale tab versions (`409 Conflict`) or blank/invalid
/// payloads without silently deleting existing limits.
pub fn apply_threshold_mutation(
    existing: &[ComparisonThresholdRule],
    previous_rules: &[ComparisonThresholdRule],
    current_version: u64,
    mutation: &ThresholdRuleMutation,
    fallback_ccy: &str,
) -> std::result::Result<
    (
        Vec<ComparisonThresholdRule>,
        Vec<ThresholdRuleChangeSummary>,
        bool,
    ),
    NamiError,
> {
    if let Some(exp) = mutation.expected_settings_version {
        if exp != current_version {
            return Err(NamiError::Conflict(format!(
                "Stale comparison settings version: expected v{exp}, but current saved settings are v{current_version}. Reload the comparison before editing limits."
            )));
        }
    }

    let op = mutation.op.trim().to_ascii_lowercase();
    match op.as_str() {
        "undo" => {
            if previous_rules == existing {
                return Err(NamiError::Validation(
                    "No previous limit state is available to undo.".to_string(),
                ));
            }
            let next = previous_rules.to_vec();
            let changes = diff_threshold_rule_sets(existing, &next, fallback_ccy);
            Ok((next, changes, true))
        }
        "clear_all" => {
            let mut changes = Vec::new();
            for old in existing {
                changes.push(ThresholdRuleChangeSummary {
                    rule_id: old.rule_id.clone(),
                    label: old.label.clone(),
                    action: "cleared".to_string(),
                    before_display: Some(format_rule_limit_display(old, fallback_ccy)),
                    after_display: None,
                    before_value: Some(old.threshold_value),
                    after_value: None,
                    currency: old.currency.clone(),
                });
            }
            let changed = !existing.is_empty();
            Ok((Vec::new(), changes, changed))
        }
        "remove" => {
            let target_id = mutation
                .rule_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if target_id.is_none() && mutation.rules.is_empty() {
                return Err(NamiError::Validation(
                    "Limit removal requires a non-empty 'rule_id' or matching rule selector; refusing blank deletion.".to_string(),
                ));
            }
            let mut next = Vec::with_capacity(existing.len());
            let mut changes = Vec::new();
            let mut removed_any = false;
            for old in existing {
                let matches_id = target_id.is_some_and(|tid| {
                    old.rule_id.eq_ignore_ascii_case(tid)
                        || old.kind.eq_ignore_ascii_case(tid)
                        || old
                            .market_role
                            .as_deref()
                            .is_some_and(|r| r.eq_ignore_ascii_case(tid))
                });
                let matches_rule = mutation
                    .rules
                    .iter()
                    .any(|mr| rules_match_identity(old, mr));
                if matches_id || matches_rule {
                    removed_any = true;
                    changes.push(ThresholdRuleChangeSummary {
                        rule_id: old.rule_id.clone(),
                        label: old.label.clone(),
                        action: "removed".to_string(),
                        before_display: Some(format_rule_limit_display(old, fallback_ccy)),
                        after_display: None,
                        before_value: Some(old.threshold_value),
                        after_value: None,
                        currency: old.currency.clone(),
                    });
                } else {
                    next.push(old.clone());
                    changes.push(ThresholdRuleChangeSummary {
                        rule_id: old.rule_id.clone(),
                        label: old.label.clone(),
                        action: "unchanged".to_string(),
                        before_display: Some(format_rule_limit_display(old, fallback_ccy)),
                        after_display: Some(format_rule_limit_display(old, fallback_ccy)),
                        before_value: Some(old.threshold_value),
                        after_value: Some(old.threshold_value),
                        currency: old.currency.clone(),
                    });
                }
            }
            Ok((next, changes, removed_any))
        }
        "replace_all" => {
            if mutation.rules.is_empty() {
                return Err(NamiError::Validation(
                    "Empty 'replace_all' rejected to prevent silent limit deletion; pass op='clear_all' to intentionally remove all limits.".to_string(),
                ));
            }
            let mut normalized = Vec::with_capacity(mutation.rules.len());
            for raw in &mutation.rules {
                normalized.push(normalize_threshold_rule(raw.clone(), fallback_ccy)?);
            }
            let changes = diff_threshold_rule_sets(existing, &normalized, fallback_ccy);
            let changed = existing != normalized.as_slice();
            Ok((normalized, changes, changed))
        }
        "add" | "update" => {
            if mutation.rules.is_empty() {
                return Err(NamiError::Validation(
                    "Limit add/update requires at least one valid rule; preserving existing limits unchanged.".to_string(),
                ));
            }
            let mut normalized = Vec::with_capacity(mutation.rules.len());
            for raw in &mutation.rules {
                normalized.push(normalize_threshold_rule(raw.clone(), fallback_ccy)?);
            }
            let mut next = existing.to_vec();
            for inc in normalized {
                if let Some(slot) = next.iter_mut().find(|old| rules_match_identity(old, &inc)) {
                    // Preserve explicit market bindings from existing rule when incoming edit only updated amount/currency!
                    let mut merged = inc;
                    if merged.market_col_keys.is_empty() && !slot.market_col_keys.is_empty() {
                        merged.market_col_keys = slot.market_col_keys.clone();
                    }
                    if merged.market_run_ids.is_empty() && !slot.market_run_ids.is_empty() {
                        merged.market_run_ids = slot.market_run_ids.clone();
                    }
                    if merged.market_role.is_none() {
                        merged.market_role = slot.market_role.clone();
                    }
                    if merged.portfolio_row_key.is_none() {
                        merged.portfolio_row_key = slot.portfolio_row_key.clone();
                    }
                    if merged.reference_portfolio_key.is_none() {
                        merged.reference_portfolio_key = slot.reference_portfolio_key.clone();
                    }
                    if merged.alternate_portfolio_key.is_none() {
                        merged.alternate_portfolio_key = slot.alternate_portfolio_key.clone();
                    }
                    *slot = merged;
                } else {
                    next.push(inc);
                }
            }
            let changes = diff_threshold_rule_sets(existing, &next, fallback_ccy);
            let changed = existing != next.as_slice();
            Ok((next, changes, changed))
        }
        other => Err(NamiError::Validation(format!(
            "Unsupported threshold mutation op '{other}'. Valid ops: add, update, remove, clear_all, replace_all, undo."
        ))),
    }
}

pub fn diff_threshold_rule_sets(
    before: &[ComparisonThresholdRule],
    after: &[ComparisonThresholdRule],
    fallback_ccy: &str,
) -> Vec<ThresholdRuleChangeSummary> {
    let mut changes = Vec::new();
    for nr in after {
        if let Some(old) = before.iter().find(|o| rules_match_identity(o, nr)) {
            let val_diff = (old.threshold_value - nr.threshold_value).abs() > 1e-12
                || old.currency != nr.currency
                || old.unit != nr.unit
                || old.kind != nr.kind
                || old.enabled != nr.enabled;
            changes.push(ThresholdRuleChangeSummary {
                rule_id: nr.rule_id.clone(),
                label: nr.label.clone(),
                action: if val_diff {
                    "updated".to_string()
                } else {
                    "unchanged".to_string()
                },
                before_display: Some(format_rule_limit_display(old, fallback_ccy)),
                after_display: Some(format_rule_limit_display(nr, fallback_ccy)),
                before_value: Some(old.threshold_value),
                after_value: Some(nr.threshold_value),
                currency: nr.currency.clone(),
            });
        } else {
            changes.push(ThresholdRuleChangeSummary {
                rule_id: nr.rule_id.clone(),
                label: nr.label.clone(),
                action: "added".to_string(),
                before_display: None,
                after_display: Some(format_rule_limit_display(nr, fallback_ccy)),
                before_value: None,
                after_value: Some(nr.threshold_value),
                currency: nr.currency.clone(),
            });
        }
    }
    for old in before {
        if !after.iter().any(|nr| rules_match_identity(old, nr)) {
            changes.push(ThresholdRuleChangeSummary {
                rule_id: old.rule_id.clone(),
                label: old.label.clone(),
                action: "removed".to_string(),
                before_display: Some(format_rule_limit_display(old, fallback_ccy)),
                after_display: None,
                before_value: Some(old.threshold_value),
                after_value: None,
                currency: old.currency.clone(),
            });
        }
    }
    // Put changed entries before unchanged so UI/Markdown highlight the actual edit first!
    changes.sort_by_key(|c| if c.action == "unchanged" { 1 } else { 0 });
    changes
}

/// Build the permutation-invariant R×C (2×2, 2×3, 3×2, or sparse, up to 6 runs)
/// Portfolio × Market-Assumptions matched matrix with cross-market portfolio summaries,
/// maximum regret, conflict detection, and optional user-defined threshold evaluation.
pub fn build_matched_matrix(
    runs: &[AnalysisRunRecord],
    ccy: &str,
    lang: &str,
) -> Option<ComparisonMatrixView> {
    build_matched_matrix_with_context(runs, None, &[], &ThresholdEvalContext::default(), ccy, lang)
}

pub fn build_matched_matrix_with_options(
    runs: &[AnalysisRunRecord],
    explicit_reference_run_id: Option<&str>,
    threshold_rules: &[ComparisonThresholdRule],
    ccy: &str,
    lang: &str,
) -> Option<ComparisonMatrixView> {
    build_matched_matrix_with_context(
        runs,
        explicit_reference_run_id,
        threshold_rules,
        &ThresholdEvalContext::default(),
        ccy,
        lang,
    )
}

pub fn build_matched_matrix_with_context(
    runs: &[AnalysisRunRecord],
    explicit_reference_run_id: Option<&str>,
    threshold_rules: &[ComparisonThresholdRule],
    eval_ctx: &ThresholdEvalContext<'_>,
    ccy: &str,
    lang: &str,
) -> Option<ComparisonMatrixView> {
    if runs.len() < 3 {
        return None;
    }
    let (row_sigs, col_sigs, row_labels, col_labels) =
        resolve_canonical_axes(runs, explicit_reference_run_id, lang);
    if row_sigs.len() < 2 || col_sigs.len() < 2 {
        return None;
    }

    let labels = build_distinguishable_labels_with_ref(runs, explicit_reference_run_id, lang);

    // Group ALL runs per (row_idx, col_idx) deterministically by `run_id` so conflicts are
    // detected identically across every permutation (never silently dropped by `or_insert`!).
    let mut grouped: IndexMap<(usize, usize), Vec<&AnalysisRunRecord>> = IndexMap::new();
    for r in runs {
        let psig = canonical_portfolio_sig(r);
        let ssig = canonical_shock_sig(r);
        if let (Some(ri), Some(ci)) = (
            row_sigs.iter().position(|s| s == &psig),
            col_sigs.iter().position(|s| s == &ssig),
        ) {
            grouped.entry((ri, ci)).or_default().push(r);
        }
    }
    for list in grouped.values_mut() {
        list.sort_by(|a, b| a.run_id.cmp(&b.run_id));
        list.dedup_by(|a, b| a.run_id == b.run_id);
    }

    let mut grid: IndexMap<(usize, usize), &AnalysisRunRecord> = IndexMap::new();
    let mut conflicting_duplicates: Vec<ConflictingDuplicateCell> = Vec::new();
    let mut comparability_warnings = Vec::new();
    let mut confounding_warnings = Vec::new();

    for ((ri, ci), list) in &grouped {
        if list.len() > 1 {
            let reasons = check_duplicate_conflicts(list, ccy);
            if !reasons.is_empty() {
                let r_lbl = row_labels
                    .get(&row_sigs[*ri])
                    .cloned()
                    .unwrap_or_else(|| format!("Row {}", ri + 1));
                let c_lbl = col_labels
                    .get(&col_sigs[*ci])
                    .cloned()
                    .unwrap_or_else(|| format!("Col {}", ci + 1));
                let rids: Vec<String> = list.iter().map(|r| r.run_id.clone()).collect();
                let w = if lang == "ja" {
                    format!(
                        "競合する重複ケース（{} × {}）: {} — {}。自動で片方を採用せず競合として表示しています。",
                        r_lbl,
                        c_lbl,
                        rids.join(", "),
                        reasons.join("; ")
                    )
                } else {
                    format!(
                        "Conflicting duplicate cell ({} × {}): {} — {}. Withholding cell attribution instead of silently picking one.",
                        r_lbl,
                        c_lbl,
                        rids.join(", "),
                        reasons.join("; ")
                    )
                };
                confounding_warnings.push(w);
                conflicting_duplicates.push(ConflictingDuplicateCell {
                    row_idx: *ri,
                    col_idx: *ci,
                    row_label: r_lbl,
                    col_label: c_lbl,
                    run_ids: rids,
                    reasons,
                });
                continue;
            }
        }
        if let Some(first) = list.first().copied() {
            grid.insert((*ri, *ci), first);
        }
    }

    // Check coverage & missing P&L on EVERY member — INCLUDING slot 0 (`runs[0]`)!
    let mut sorted_runs: Vec<&AnalysisRunRecord> = runs.iter().collect();
    sorted_runs.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    for r in &sorted_runs {
        let has_cov_gap = r.data_complete == Some(false)
            || r.excluded_balance_count > 0
            || r.coverage.as_ref().is_some_and(|c| {
                c.unknown_value_count > 0 || c.stale_price_count > 0 || c.unmodeled_weight > 1e-6
            });
        if has_cov_gap {
            let w = if lang == "ja" {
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
            if !comparability_warnings.contains(&w) {
                comparability_warnings.push(w);
            }
        }
        if run_total_pnl(r).is_none() {
            let w = if lang == "ja" {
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
            if !comparability_warnings.contains(&w) {
                comparability_warnings.push(w);
            }
        }
    }

    // Pairwise confounding checks against canonical anchor run (permutation-invariant)
    let first = sorted_runs[0];
    let nav0 = run_nav_in_ccy(first, ccy);
    for r in sorted_runs.iter().skip(1) {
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

    // Build all cells + explicit $0 missing-cell offers + conflict markers!
    let mut cells = Vec::with_capacity(row_sigs.len() * col_sigs.len());
    let mut missing_cells_count = 0usize;
    for (ri, r_entry) in rows.iter().enumerate() {
        for (ci, c_entry) in cols.iter().enumerate() {
            if let Some(conflict) = conflicting_duplicates
                .iter()
                .find(|c| c.row_idx == ri && c.col_idx == ci)
            {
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
                    status: "conflict".to_string(),
                    direction: Some("unavailable".to_string()),
                    conflict_run_ids: conflict.run_ids.clone(),
                    missing_offer: None,
                });
            } else if let Some(run) = grid.get(&(ri, ci)).copied() {
                let (pct, rep) = run_net_pnl_pct_and_rep(run, ccy);
                let dir = match pct {
                    Some(v) if v > 1e-9 => Some("gain".to_string()),
                    Some(v) if v < -1e-9 => Some("loss".to_string()),
                    Some(_) => Some("flat".to_string()),
                    None => Some("unavailable".to_string()),
                };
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
                    direction: dir,
                    conflict_run_ids: Vec::new(),
                    missing_offer: None,
                });
            } else {
                missing_cells_count += 1;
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
                                "Run the missing case ({} under {}, keeping all locks)",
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
                    direction: Some("unavailable".to_string()),
                    conflict_run_ids: Vec::new(),
                    missing_offer: offer,
                });
            }
        }
    }

    // Portfolio change effect (Row ri - Row 0) across EVERY non-reference row and EVERY market column
    let mut portfolio_effects_by_col = Vec::new();
    for ri in 1..rows.len() {
        for (ci, c_entry) in cols.iter().enumerate() {
            let base_r = grid.get(&(0, ci)).copied();
            let targ_r = grid.get(&(ri, ci)).copied();
            let key = if ri == 1 {
                format!("col_{ci}")
            } else {
                format!("r{ri}_col_{ci}")
            };
            match (base_r, targ_r) {
                (Some(a), Some(b)) => {
                    let (pa, ra) = run_net_pnl_pct_and_rep(a, ccy);
                    let (pb, rb) = run_net_pnl_pct_and_rep(b, ccy);
                    let dp = pa.zip(pb).map(|(x, y)| clean_zero(y - x));
                    let dr = ra.zip(rb).map(|(x, y)| clean_zero(y - x));
                    let available = dp.is_some();
                    let regime = classify_market_regime(pa, pb);
                    let direction = classify_delta_direction(dp);
                    let formula = match (ra, rb, dr, dp) {
                        (Some(va), Some(vb), Some(vd), Some(vdp)) => Some(format!(
                            "{} − ({}) = {} ({})",
                            format_signed_money(vb, ccy),
                            format_signed_money(va, ccy),
                            format_signed_money(vd, ccy),
                            format_signed_pp(vdp),
                        )),
                        (_, _, _, Some(vdp)) => Some(format!(
                            "{} − ({}) = {}",
                            format_signed_pct(pb.unwrap_or(0.0)),
                            format_signed_pct(pa.unwrap_or(0.0)),
                            format_signed_pp(vdp),
                        )),
                        _ => None,
                    };
                    let explanation = format_signed_portfolio_effect_sentence(
                        &c_entry.label,
                        &rows[0].label,
                        &rows[ri].label,
                        dr,
                        dp,
                        regime,
                        ccy,
                        lang,
                    );
                    portfolio_effects_by_col.push(ComparisonMatrixDiff {
                        key,
                        label: if lang == "ja" {
                            format!(
                                "{}での変更効果（{} − {}）",
                                c_entry.label, rows[ri].label, rows[0].label
                            )
                        } else {
                            format!(
                                "{} vs {} under {}",
                                rows[ri].label, rows[0].label, c_entry.label
                            )
                        },
                        row_idx: Some(ri),
                        col_idx: Some(ci),
                        baseline_row_idx: Some(0),
                        baseline_col_idx: Some(ci),
                        from_run_id: Some(a.run_id.clone()),
                        to_run_id: Some(b.run_id.clone()),
                        baseline_pnl_pct: pa,
                        baseline_pnl_reporting: ra,
                        target_pnl_pct: pb,
                        target_pnl_reporting: rb,
                        delta_pct: dp,
                        delta_reporting: dr,
                        available,
                        direction: Some(direction.to_string()),
                        market_regime: Some(regime.to_string()),
                        explanation,
                        formula,
                        driver_summary: None,
                    });
                }
                _ => {
                    let explanation = if lang == "ja" {
                        format!(
                            "{}の下での対応ケース（{}）が未計算または競合しているため比較できません。",
                            c_entry.label, rows[ri].label
                        )
                    } else {
                        format!(
                            "Unavailable: missing or conflicting matched case for {} under {}.",
                            rows[ri].label, c_entry.label
                        )
                    };
                    portfolio_effects_by_col.push(ComparisonMatrixDiff {
                        key,
                        label: if lang == "ja" {
                            format!("{}での変更効果（未計算）", c_entry.label)
                        } else {
                            format!("{} under {} (unavailable)", rows[ri].label, c_entry.label)
                        },
                        row_idx: Some(ri),
                        col_idx: Some(ci),
                        baseline_row_idx: Some(0),
                        baseline_col_idx: Some(ci),
                        from_run_id: base_r.map(|r| r.run_id.clone()),
                        to_run_id: targ_r.map(|r| r.run_id.clone()),
                        baseline_pnl_pct: base_r.and_then(run_total_pnl),
                        baseline_pnl_reporting: base_r.and_then(|r| {
                            run_total_pnl(r)
                                .zip(run_nav_in_ccy(r, ccy))
                                .map(|(p, n)| p * n)
                        }),
                        target_pnl_pct: targ_r.and_then(run_total_pnl),
                        target_pnl_reporting: targ_r.and_then(|r| {
                            run_total_pnl(r)
                                .zip(run_nav_in_ccy(r, ccy))
                                .map(|(p, n)| p * n)
                        }),
                        delta_pct: None,
                        delta_reporting: None,
                        available: false,
                        direction: Some("unavailable".to_string()),
                        market_regime: Some("unknown".to_string()),
                        explanation,
                        formula: None,
                        driver_summary: None,
                    });
                }
            }
        }
    }

    // Market / shock change effect (Col ci - Col 0) across EVERY row and EVERY non-reference column
    let mut shock_effects_by_row = Vec::new();
    for ci in 1..cols.len() {
        for (ri, r_entry) in rows.iter().enumerate() {
            let base_r = grid.get(&(ri, 0)).copied();
            let targ_r = grid.get(&(ri, ci)).copied();
            let key = if ci == 1 {
                format!("row_{ri}")
            } else {
                format!("row_{ri}_col_{ci}")
            };
            match (base_r, targ_r) {
                (Some(a), Some(b)) => {
                    let (pa, ra) = run_net_pnl_pct_and_rep(a, ccy);
                    let (pb, rb) = run_net_pnl_pct_and_rep(b, ccy);
                    let dp = pa.zip(pb).map(|(x, y)| clean_zero(y - x));
                    let dr = ra.zip(rb).map(|(x, y)| clean_zero(y - x));
                    let available = dp.is_some();
                    let regime = classify_market_regime(pa, pb);
                    let direction = classify_delta_direction(dp);
                    let val_s = dr
                        .map(|v| format_signed_money(v, ccy))
                        .or_else(|| dp.map(format_signed_pp))
                        .unwrap_or_else(|| "—".to_string());
                    let pp_s = dp.map(format_signed_pp).unwrap_or_else(|| "—".to_string());
                    let explanation = if !available {
                        if lang == "ja" {
                            format!(
                                "{} の損益が欠落しているため市場差を算出できません。",
                                r_entry.label
                            )
                        } else {
                            format!(
                                "Market difference unavailable for {} due to missing P&L.",
                                r_entry.label
                            )
                        }
                    } else if lang == "ja" {
                        format!(
                            "{}における {} → {} の損益差は {}（{}）です。",
                            r_entry.label, cols[0].label, cols[ci].label, val_s, pp_s
                        )
                    } else {
                        format!(
                            "Market move ({} → {}) on {}: {} ({}).",
                            cols[0].label, cols[ci].label, r_entry.label, val_s, pp_s
                        )
                    };
                    shock_effects_by_row.push(ComparisonMatrixDiff {
                        key,
                        label: if lang == "ja" {
                            format!(
                                "{}での市場差（{} − {}）",
                                r_entry.label, cols[ci].label, cols[0].label
                            )
                        } else {
                            format!(
                                "{} vs {} on {}",
                                cols[ci].label, cols[0].label, r_entry.label
                            )
                        },
                        row_idx: Some(ri),
                        col_idx: Some(ci),
                        baseline_row_idx: Some(ri),
                        baseline_col_idx: Some(0),
                        from_run_id: Some(a.run_id.clone()),
                        to_run_id: Some(b.run_id.clone()),
                        baseline_pnl_pct: pa,
                        baseline_pnl_reporting: ra,
                        target_pnl_pct: pb,
                        target_pnl_reporting: rb,
                        delta_pct: dp,
                        delta_reporting: dr,
                        available,
                        direction: Some(direction.to_string()),
                        market_regime: Some(regime.to_string()),
                        explanation,
                        formula: None,
                        driver_summary: None,
                    });
                }
                _ => {
                    let explanation = if lang == "ja" {
                        format!(
                            "{}に対する {} のケースが未計算または競合しています。",
                            r_entry.label, cols[ci].label
                        )
                    } else {
                        format!(
                            "Unavailable: missing or conflicting {} case for {}.",
                            cols[ci].label, r_entry.label
                        )
                    };
                    shock_effects_by_row.push(ComparisonMatrixDiff {
                        key,
                        label: if lang == "ja" {
                            format!("{}での市場差（未計算）", r_entry.label)
                        } else {
                            format!(
                                "{} vs {} on {} (unavailable)",
                                cols[ci].label, cols[0].label, r_entry.label
                            )
                        },
                        row_idx: Some(ri),
                        col_idx: Some(ci),
                        baseline_row_idx: Some(ri),
                        baseline_col_idx: Some(0),
                        from_run_id: base_r.map(|r| r.run_id.clone()),
                        to_run_id: targ_r.map(|r| r.run_id.clone()),
                        baseline_pnl_pct: base_r.and_then(run_total_pnl),
                        baseline_pnl_reporting: base_r.and_then(|r| {
                            run_total_pnl(r)
                                .zip(run_nav_in_ccy(r, ccy))
                                .map(|(p, n)| p * n)
                        }),
                        target_pnl_pct: targ_r.and_then(run_total_pnl),
                        target_pnl_reporting: targ_r.and_then(|r| {
                            run_total_pnl(r)
                                .zip(run_nav_in_ccy(r, ccy))
                                .map(|(p, n)| p * n)
                        }),
                        delta_pct: None,
                        delta_reporting: None,
                        available: false,
                        direction: Some("unavailable".to_string()),
                        market_regime: Some("unknown".to_string()),
                        explanation,
                        formula: None,
                        driver_summary: None,
                    });
                }
            }
        }
    }

    // Multi-pair interactions for every complete (0,0)-(0,ci)-(ri,0)-(ri,ci) rectangle.
    // Never uses `?` so one cell missing P&L never drops the entire matrix!
    let mut interactions = Vec::new();
    for ri in 1..rows.len() {
        for ci in 1..cols.len() {
            if let (Some(a), Some(b), Some(c), Some(d)) = (
                grid.get(&(0, 0)).copied(),
                grid.get(&(0, ci)).copied(),
                grid.get(&(ri, 0)).copied(),
                grid.get(&(ri, ci)).copied(),
            ) {
                if let (Some(pa), Some(pb), Some(pc), Some(pd)) = (
                    run_total_pnl(a),
                    run_total_pnl(b),
                    run_total_pnl(c),
                    run_total_pnl(d),
                ) {
                    let inter = build_interaction_detail(
                        a,
                        b,
                        c,
                        d,
                        pa,
                        pb,
                        pc,
                        pd,
                        ri,
                        0,
                        ci,
                        &cols[0].label,
                        &cols[ci].label,
                        ccy,
                        lang,
                    );
                    interactions.push(inter);
                }
            }
        }
    }
    let interaction = interactions.first().cloned();

    // Portfolio-level cross-market summary (wins, ties, losses, worst/best, maximum regret)
    let (portfolio_summaries, minimax_regret_row_idx, dominance_summary) =
        build_portfolio_cross_market_summaries(&rows, &cols, &grid, ccy, lang);

    // Optional user-defined threshold evaluation (bound to explicit markets + currency)
    let threshold_evaluation = if !threshold_rules.is_empty() || !eval_ctx.limit_changes.is_empty()
    {
        Some(Box::new(evaluate_threshold_rules(
            threshold_rules,
            eval_ctx,
            &rows,
            &cols,
            &cells,
            &grid,
            &portfolio_effects_by_col,
            &portfolio_summaries,
            first,
            ccy,
            lang,
        )))
    } else {
        None
    };

    Some(ComparisonMatrixView {
        row_dimension_label: if lang == "ja" {
            "ポートフォリオ構成".to_string()
        } else {
            "Portfolio".to_string()
        },
        col_dimension_label: if lang == "ja" {
            "市場シナリオ".to_string()
        } else {
            "Market".to_string()
        },
        rows,
        cols,
        cells,
        reference_row_idx: 0,
        portfolio_effects_by_col,
        shock_effects_by_row,
        interaction,
        interactions,
        portfolio_summaries,
        minimax_regret_row_idx,
        dominance_summary,
        conflicting_duplicates,
        threshold_evaluation,
        comparability_warnings,
        confounding_warnings,
        missing_cells_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn format_signed_portfolio_effect_sentence(
    market_label: &str,
    base_port_label: &str,
    alt_port_label: &str,
    delta_rep: Option<f64>,
    delta_pct: Option<f64>,
    regime: &str,
    ccy: &str,
    lang: &str,
) -> String {
    let Some(dp) = delta_pct else {
        return if lang == "ja" {
            format!("{market_label} の損益データが欠落しているため差分を算出できません。")
        } else {
            format!("Unavailable under {market_label}: P&L is missing.")
        };
    };
    let signed_val = delta_rep
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format_signed_pp(dp));
    let abs_val = delta_rep
        .map(|v| format_money(v.abs(), ccy))
        .unwrap_or_else(|| format!("{:.4} pp", dp.abs() * 100.0));
    let pp_s = format_signed_pp(dp);

    if dp.abs() <= 1e-9 {
        return if lang == "ja" {
            format!("{market_label} では {alt_port_label} と {base_port_label} の差はありません（0.00）。")
        } else {
            format!(
                "Under {market_label}, {alt_port_label} vs {base_port_label} is unchanged (0.00)."
            )
        };
    }

    match (regime, dp > 0.0, lang == "ja") {
        ("loss", true, false) => format!(
            "Under {market_label}, {alt_port_label} avoided {abs_val} of loss vs {base_port_label} ({signed_val} / {pp_s})."
        ),
        ("loss", true, true) => format!(
            "{market_label} では {alt_port_label} が {base_port_label} に比べて損失を {abs_val} 抑えました（{signed_val} / {pp_s}）。"
        ),
        ("loss", false, false) => format!(
            "Under {market_label}, {alt_port_label} deepened the loss by {abs_val} vs {base_port_label} ({signed_val} / {pp_s})."
        ),
        ("loss", false, true) => format!(
            "{market_label} では {alt_port_label} が {base_port_label} に比べて損失を {abs_val} 拡大させました（{signed_val} / {pp_s}）。"
        ),
        ("gain", false, false) => format!(
            "Under {market_label}, {alt_port_label} gave up {abs_val} of gain vs {base_port_label} ({signed_val} / {pp_s})."
        ),
        ("gain", false, true) => format!(
            "{market_label} では {alt_port_label} が {base_port_label} に比べて利益を {abs_val} 失いました（{signed_val} / {pp_s}）。"
        ),
        ("gain", true, false) => format!(
            "Under {market_label}, {alt_port_label} added {abs_val} of gain vs {base_port_label} ({signed_val} / {pp_s})."
        ),
        ("gain", true, true) => format!(
            "{market_label} では {alt_port_label} が {base_port_label} に比べて利益を {abs_val} 上乗せしました（{signed_val} / {pp_s}）。"
        ),
        (_, _, true) => format!(
            "{market_label} での {alt_port_label} − {base_port_label} の損益差は {signed_val}（{pp_s}）です。"
        ),
        (_, _, false) => format!(
            "Under {market_label}, {alt_port_label} minus {base_port_label} is {signed_val} ({pp_s})."
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_interaction_detail(
    a: &AnalysisRunRecord,
    b: &AnalysisRunRecord,
    c: &AnalysisRunRecord,
    d: &AnalysisRunRecord,
    pa: f64,
    pb: f64,
    pc: f64,
    pd: f64,
    row_idx: usize,
    col0_idx: usize,
    col1_idx: usize,
    col0_label: &str,
    col1_label: &str,
    ccy: &str,
    lang: &str,
) -> ComparisonInteractionDetail {
    let trim0_pct = clean_zero(pc - pa);
    let trim1_pct = clean_zero(pd - pb);
    let shock0_pct = clean_zero(pb - pa);
    let shock1_pct = clean_zero(pd - pc);
    let inter_pct = clean_zero(trim1_pct - trim0_pct);
    let combined_pct = clean_zero(pd - pa);

    let ra = run_nav_in_ccy(a, ccy).map(|n| pa * n);
    let rb = run_nav_in_ccy(b, ccy).map(|n| pb * n);
    let rc = run_nav_in_ccy(c, ccy).map(|n| pc * n);
    let rd = run_nav_in_ccy(d, ccy).map(|n| pd * n);

    let trim0_rep = ra.zip(rc).map(|(x, y)| clean_zero(y - x));
    let trim1_rep = rb.zip(rd).map(|(x, y)| clean_zero(y - x));
    let shock0_rep = ra.zip(rb).map(|(x, y)| clean_zero(y - x));
    let shock1_rep = rc.zip(rd).map(|(x, y)| clean_zero(y - x));
    let inter_rep = trim0_rep.zip(trim1_rep).map(|(t0, t1)| clean_zero(t1 - t0));
    let combined_rep = ra.zip(rd).map(|(x, y)| clean_zero(y - x));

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
    let (kt_name, kt_c0_pct, kt_c0_rep, kt_c1_pct, kt_c1_rep) = if let Some((tk, _)) = key_tk {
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
        .unwrap_or_else(|| format_signed_pp(inter_pct));
    let t0_s = trim0_rep
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format_signed_pp(trim0_pct));
    let t1_s = trim1_rep
        .map(|v| format_signed_money(v, ccy))
        .unwrap_or_else(|| format_signed_pp(trim1_pct));
    let col1_regime = classify_market_regime(Some(pb), Some(pd));
    let col0_regime = classify_market_regime(Some(pa), Some(pc));

    let explanation_markdown = if let (Some(tk), Some(c0r), Some(c1r)) =
        (&kt_name, kt_c0_rep, kt_c1_rep)
    {
        let c0_s = format_signed_money(c0r, ccy);
        let c1_s = format_signed_money(c1r, ccy);
        let tk_diff_s = format_signed_money(c1r - c0r, ccy);
        if col0_regime == "loss" && col1_regime == "gain" {
            // Downturn vs Rebound swing: keep swing (-S$1,045.70) strictly distinct from rebound cost (-S$349.56)!
            if lang == "ja" {
                format!(
                    "**市場間の効果差（{col0_label} → {col1_label}: {inter_s} / {}）:** `{tk}` の寄与が下落時の {c0_s} から反発時の {c1_s}（差 {tk_diff_s}）へ反転したため、変更効果は {t0_s} から {t1_s} へ変化しました（反発シナリオ単独の利益減少は {t1_s} です）。※仮説試算であり予測ではありません。",
                    format_signed_pp(inter_pct)
                )
            } else {
                format!(
                    "**Cross-market swing ({col0_label} → {col1_label}: {inter_s} / {}):** `{tk}`'s contribution swung from {c0_s} in {col0_label} to {c1_s} in {col1_label} ({tk_diff_s}), shifting the portfolio change's effect from {t0_s} to {t1_s} (the standalone effect in {col1_label} itself is {t1_s}). *Hypothetical modeled scenario comparison; not a forecast.*",
                    format_signed_pp(inter_pct)
                )
            }
        } else if lang == "ja" {
            format!(
                "**交互作用（{col0_label} → {col1_label}: {inter_s} / {}）:** `{tk}` の基準ポートフォリオ寄与が {c0_s} から {c1_s}（差 {tk_diff_s}）へ変化したため、ポートフォリオ変更の効果は {col0_label} の {t0_s} から {col1_label} の {t1_s} へ変化しました。※仮説試算であり予測ではありません。",
                format_signed_pp(inter_pct)
            )
        } else {
            format!(
                "**Interaction ({col0_label} → {col1_label}: {inter_s} / {}):** `{tk}`'s baseline contribution moved from {c0_s} to {c1_s} ({tk_diff_s}), shifting the portfolio change's effect from {t0_s} under {col0_label} to {t1_s} under {col1_label}. *Hypothetical modeled scenario comparison; not a forecast.*",
                format_signed_pp(inter_pct)
            )
        }
    } else if lang == "ja" {
        format!(
            "**交互作用（{col0_label} → {col1_label}: {inter_s} / {}）:** {col0_label} での変更効果（{t0_s}）と {col1_label} での変更効果（{t1_s}）の差です。※仮説試算です。",
            format_signed_pp(inter_pct)
        )
    } else {
        format!(
            "**Interaction ({col0_label} → {col1_label}: {inter_s} / {}):** Difference between the portfolio change under {col1_label} ({t1_s}) versus {col0_label} ({t0_s}). *Hypothetical scenario comparison.*",
            format_signed_pp(inter_pct)
        )
    };

    ComparisonInteractionDetail {
        label: Some(format!("{col0_label} → {col1_label}")),
        row_idx: Some(row_idx),
        col0_idx: Some(col0_idx),
        col1_idx: Some(col1_idx),
        col0_label: Some(col0_label.to_string()),
        col1_label: Some(col1_label.to_string()),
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
    }
}

#[allow(clippy::type_complexity)]
fn build_portfolio_cross_market_summaries(
    rows: &[ComparisonAxisEntry],
    cols: &[ComparisonAxisEntry],
    grid: &IndexMap<(usize, usize), &AnalysisRunRecord>,
    ccy: &str,
    lang: &str,
) -> (
    Vec<PortfolioCrossMarketSummary>,
    Option<usize>,
    Option<String>,
) {
    let total_markets = cols.len();
    // For each market column, find the best comparable P&L across rows present with valid P&L
    let mut col_best_pct: Vec<Option<f64>> = vec![None; total_markets];
    let mut col_best_rep: Vec<Option<f64>> = vec![None; total_markets];
    let mut col_present_count: Vec<usize> = vec![0; total_markets];
    for ci in 0..total_markets {
        let mut best_p: Option<f64> = None;
        let mut best_r: Option<f64> = None;
        for ri in 0..rows.len() {
            if let Some(run) = grid.get(&(ri, ci)).copied() {
                let (p_opt, r_val) = run_net_pnl_pct_and_rep(run, ccy);
                if let Some(p) = p_opt {
                    col_present_count[ci] += 1;
                    if best_p.map(|bp| p > bp).unwrap_or(true) {
                        best_p = Some(p);
                        best_r = r_val;
                    }
                }
            }
        }
        col_best_pct[ci] = best_p;
        col_best_rep[ci] = best_r;
    }

    let mut summaries = Vec::with_capacity(rows.len());
    for (ri, r_entry) in rows.iter().enumerate() {
        let mut present_markets = 0usize;
        let mut matched_markets = 0usize;
        let mut wins = 0usize;
        let mut ties = 0usize;
        let mut losses = 0usize;
        let mut best_pnl_pct: Option<f64> = None;
        let mut best_pnl_rep: Option<f64> = None;
        let mut best_market_label: Option<String> = None;
        let mut worst_pnl_pct: Option<f64> = None;
        let mut worst_pnl_rep: Option<f64> = None;
        let mut worst_market_label: Option<String> = None;
        let mut max_regret_pct: Option<f64> = None;
        let mut max_regret_rep: Option<f64> = None;
        let mut max_regret_market_key: Option<String> = None;
        let mut max_regret_market_label: Option<String> = None;
        let mut partial_regret_coverage = false;

        for (ci, c_entry) in cols.iter().enumerate() {
            let Some(run) = grid.get(&(ri, ci)).copied() else {
                partial_regret_coverage = true;
                continue;
            };
            let (p_opt, rep) = run_net_pnl_pct_and_rep(run, ccy);
            let Some(p) = p_opt else {
                partial_regret_coverage = true;
                continue;
            };
            present_markets += 1;

            if best_pnl_pct.map(|bp| p > bp).unwrap_or(true) {
                best_pnl_pct = Some(p);
                best_pnl_rep = rep;
                best_market_label = Some(c_entry.label.clone());
            }
            if worst_pnl_pct.map(|wp| p < wp).unwrap_or(true) {
                worst_pnl_pct = Some(p);
                worst_pnl_rep = rep;
                worst_market_label = Some(c_entry.label.clone());
            }

            if col_present_count[ci] < rows.len() {
                partial_regret_coverage = true;
            }
            if col_present_count[ci] >= 2 {
                matched_markets += 1;
                if let Some(col_max_p) = col_best_pct[ci] {
                    let regret_p = clean_zero((col_max_p - p).max(0.0));
                    let regret_r = col_best_rep[ci]
                        .zip(rep)
                        .map(|(bm, rm)| clean_zero((bm - rm).max(0.0)));
                    // Count win / tie / loss against other comparable portfolios in this market
                    let mut all_tied = true;
                    let mut beaten = false;
                    for r2 in 0..rows.len() {
                        if r2 == ri {
                            continue;
                        }
                        if let Some(other_p) = grid
                            .get(&(r2, ci))
                            .copied()
                            .and_then(|r| run_net_pnl_pct_and_rep(r, ccy).0)
                        {
                            if (other_p - p).abs() > 1e-9 {
                                all_tied = false;
                            }
                            if other_p > p + 1e-9 {
                                beaten = true;
                            }
                        }
                    }
                    if all_tied {
                        ties += 1;
                    } else if beaten {
                        losses += 1;
                    } else {
                        wins += 1;
                    }

                    if max_regret_pct
                        .map(|mr| regret_p > mr + 1e-12)
                        .unwrap_or(true)
                    {
                        max_regret_pct = Some(regret_p);
                        max_regret_rep = regret_r;
                        max_regret_market_key = Some(c_entry.key.clone());
                        max_regret_market_label = Some(c_entry.label.clone());
                    }
                }
            }
        }

        summaries.push(PortfolioCrossMarketSummary {
            row_idx: ri,
            portfolio_key: r_entry.key.clone(),
            portfolio_label: r_entry.label.clone(),
            is_reference: ri == 0,
            present_markets,
            total_markets,
            missing_markets: total_markets.saturating_sub(present_markets),
            matched_markets,
            wins,
            ties,
            losses,
            best_pnl_pct,
            best_pnl_reporting: best_pnl_rep,
            best_market_label,
            worst_pnl_pct,
            worst_pnl_reporting: worst_pnl_rep,
            worst_market_label,
            max_regret_pct,
            max_regret_reporting: max_regret_rep,
            max_regret_market_key,
            max_regret_market_label,
            partial_regret_coverage,
            shared_subset_only: matched_markets < total_markets,
        });
    }

    let minimax_regret_row_idx = summaries
        .iter()
        .filter(|s| s.matched_markets > 0 && s.max_regret_pct.is_some())
        .min_by(|a, b| {
            a.max_regret_pct
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.max_regret_pct.unwrap_or(f64::INFINITY))
                .then_with(|| a.row_idx.cmp(&b.row_idx))
        })
        .map(|s| s.row_idx);

    let dominance_summary = if summaries.len() >= 2 {
        let all_matched_positive = summaries.iter().all(|s| s.matched_markets > 0);
        if !all_matched_positive {
            None
        } else if let Some(dom) = summaries
            .iter()
            .find(|s| s.losses == 0 && s.wins > 0 && s.matched_markets == total_markets)
        {
            Some(if lang == "ja" {
                format!(
                    "一致する全 {} 市場で「{}」が優位（勝 {}・分 {}・負 {}、最大リグレット 0）。",
                    total_markets, dom.portfolio_label, dom.wins, dom.ties, dom.losses
                )
            } else {
                format!(
                    "{} leads or ties across all {} matched markets ({}W / {}T / {}L, max regret 0).",
                    dom.portfolio_label, total_markets, dom.wins, dom.ties, dom.losses
                )
            })
        } else {
            let subset_note_en = if summaries.iter().any(|s| s.shared_subset_only) {
                " (evaluated on shared matched markets only)"
            } else {
                ""
            };
            let subset_note_ja = if summaries.iter().any(|s| s.shared_subset_only) {
                "（一致する共通市場サブセットのみで集計）"
            } else {
                ""
            };
            let parts: Vec<String> = summaries
                .iter()
                .map(|s| {
                    let mr = s
                        .max_regret_reporting
                        .map(|v| format_money(v, ccy))
                        .or_else(|| s.max_regret_pct.map(|v| format!("{:.4} pp", v * 100.0)))
                        .unwrap_or_else(|| "—".to_string());
                    if lang == "ja" {
                        format!(
                            "{}: {}勝{}分{}敗・最大リグレット {}",
                            s.portfolio_label, s.wins, s.ties, s.losses, mr
                        )
                    } else {
                        format!(
                            "{}: {}W/{}T/{}L, max regret {}",
                            s.portfolio_label, s.wins, s.ties, s.losses, mr
                        )
                    }
                })
                .collect();
            Some(if lang == "ja" {
                format!(
                    "すべての市場で優位となるポートフォリオはありません{subset_note_ja}。{}",
                    parts.join(" / ")
                )
            } else {
                format!(
                    "Neither portfolio wins in every market{subset_note_en}: {}.",
                    parts.join("; ")
                )
            })
        }
    } else {
        None
    };

    (summaries, minimax_regret_row_idx, dominance_summary)
}

/// Dynamically localize canonical saved threshold rule labels for the active display language
/// while preserving `rule_id`, original currency, and unrounded `threshold_value`.
pub fn localize_threshold_rule_label(
    rule: &ComparisonThresholdRule,
    eff_threshold: f64,
    ccy: &str,
    lang: &str,
) -> String {
    let orig_ccy = rule.currency.as_deref().unwrap_or(ccy);
    let val_disp = if rule.unit == "reporting_money" {
        if orig_ccy.eq_ignore_ascii_case(ccy) {
            format_threshold_val(Some(rule.threshold_value), &rule.unit, orig_ccy)
        } else {
            format!(
                "{} ({})",
                format_threshold_val(Some(eff_threshold), &rule.unit, ccy),
                format_threshold_val(Some(rule.threshold_value), &rule.unit, orig_ccy),
            )
        }
    } else {
        format_threshold_val(Some(eff_threshold), &rule.unit, ccy)
    };
    let role = rule.market_role.as_deref().unwrap_or("");
    match rule.kind.as_str() {
        "min_savings" | "min_delta_vs_baseline" => {
            if lang == "ja" {
                match role {
                    "selloff" | "downturn" | "loss" => {
                        format!("下落シナリオで損失を {val_disp} 以上抑える")
                    }
                    "rebound" | "rally" | "upside" | "gain" => {
                        format!("反発シナリオで {val_disp} 以上改善")
                    }
                    _ => format!("基準比で {val_disp} 以上改善"),
                }
            } else {
                match role {
                    "selloff" | "downturn" | "loss" => {
                        format!("Save >= {val_disp} in each sell-off")
                    }
                    "rebound" | "rally" | "upside" | "gain" => {
                        format!("Improve >= {val_disp} in rebound")
                    }
                    _ => format!("Improve >= {val_disp} vs baseline"),
                }
            }
        }
        "max_upside_cost" | "max_drag_vs_baseline" => {
            if lang == "ja" {
                match role {
                    "rebound" | "rally" | "upside" | "gain" => {
                        format!("反発時の利益減少を {val_disp} 以内に抑える")
                    }
                    _ => format!("基準比の機会損失を {val_disp} 以内に抑える"),
                }
            } else {
                match role {
                    "rebound" | "rally" | "upside" | "gain" => {
                        format!("Give up <= {val_disp} in rebound")
                    }
                    _ => format!("Drag <= {val_disp} vs baseline"),
                }
            }
        }
        "max_regret" => {
            if lang == "ja" {
                format!("最大リグレット {val_disp} 以内")
            } else {
                format!("Max regret <= {val_disp}")
            }
        }
        "min_absolute_pnl" => {
            if lang == "ja" {
                format!("損益 {val_disp} 以上")
            } else {
                format!("P&L >= {val_disp}")
            }
        }
        _ => rule.label.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_threshold_rules(
    rules: &[ComparisonThresholdRule],
    eval_ctx: &ThresholdEvalContext<'_>,
    rows: &[ComparisonAxisEntry],
    cols: &[ComparisonAxisEntry],
    cells: &[ComparisonMatrixCell],
    grid: &IndexMap<(usize, usize), &AnalysisRunRecord>,
    portfolio_effects: &[ComparisonMatrixDiff],
    portfolio_summaries: &[PortfolioCrossMarketSummary],
    fx_anchor_run: &AnalysisRunRecord,
    ccy: &str,
    lang: &str,
) -> ComparisonThresholdEvaluation {
    let ref_port_label = rows
        .first()
        .map(|r| r.label.clone())
        .unwrap_or_else(|| "Full book".to_string());
    let alt_port_label = rows
        .get(1)
        .map(|r| r.label.clone())
        .unwrap_or_else(|| "Alternate".to_string());

    let mut checks: Vec<ComparisonThresholdCheck> = Vec::new();
    let mut missing_cases: Vec<MissingCaseOffer> = Vec::new();
    let mut borderline_notes: Vec<String> = Vec::new();
    let mut active_rules: Vec<ComparisonThresholdRule> =
        rules.iter().filter(|r| r.enabled).cloned().collect();
    let base_threshold_currency = active_rules.iter().find_map(|r| r.currency.clone());

    for rule in &mut active_rules {
        let target_row_idx = rule
            .alternate_portfolio_key
            .as_deref()
            .or(rule.portfolio_row_key.as_deref())
            .and_then(|k| rows.iter().position(|r| r.key == k))
            .unwrap_or(1)
            .min(rows.len().saturating_sub(1));

        // Convert threshold from rule's original currency into active display currency via pinned FX!
        let (eff_threshold, fx_missing) = if rule.unit == "reporting_money" {
            let orig_ccy = rule.currency.as_deref().unwrap_or(ccy);
            match convert_amount_via_run_fx(fx_anchor_run, rule.threshold_value, orig_ccy, ccy) {
                Some(converted) => (converted, false),
                None => (rule.threshold_value, true),
            }
        } else {
            (rule.threshold_value, false)
        };
        let localized_label = localize_threshold_rule_label(rule, eff_threshold, ccy, lang);
        rule.label = localized_label.clone();

        // Handle portfolio-level `max_regret` rule
        if rule.kind == "max_regret" {
            let summary = portfolio_summaries.get(target_row_idx);
            let observed = summary.and_then(|s| {
                if rule.unit == "reporting_money" {
                    s.max_regret_reporting
                } else if rule.unit == "pct_points" {
                    s.max_regret_pct.map(|v| v * 100.0)
                } else {
                    s.max_regret_pct
                }
            });
            let partial = summary.map(|s| s.partial_regret_coverage).unwrap_or(true);
            let (status, margin, missing_reason) = if fx_missing {
                (
                    "not_evaluable",
                    None,
                    Some("Pinned FX conversion unavailable for threshold currency.".to_string()),
                )
            } else if partial {
                (
                    "not_evaluable",
                    None,
                    Some("Incomplete market coverage: max regret cannot be verified with missing cells.".to_string()),
                )
            } else if let Some(obs) = observed {
                let m = clean_zero(eff_threshold - obs);
                (
                    if obs <= eff_threshold + 1e-9 {
                        "pass"
                    } else {
                        "fail"
                    },
                    Some(m),
                    None,
                )
            } else {
                (
                    "not_evaluable",
                    None,
                    Some("Max regret is unavailable for this portfolio.".to_string()),
                )
            };
            let is_sub_minor = margin.is_some_and(|m| is_sub_minor_nonzero(m, &rule.unit, ccy));
            let obs_disp = format_threshold_val_precise(observed, &rule.unit, ccy, is_sub_minor);
            let thr_disp = format_threshold_val(Some(eff_threshold), &rule.unit, ccy);
            let mar_disp = format_threshold_margin_precise(margin, &rule.unit, ccy, lang);
            checks.push(ComparisonThresholdCheck {
                rule_id: rule.rule_id.clone(),
                label: rule.label.clone(),
                kind: rule.kind.clone(),
                market_col_key: "__all__".to_string(),
                market_label: if lang == "ja" {
                    "全一致市場（最大リグレット）".to_string()
                } else {
                    "All matched markets (max regret)".to_string()
                },
                baseline_run_id: None,
                alternate_run_id: None,
                status: status.to_string(),
                observed_value: observed,
                threshold_value: eff_threshold,
                margin,
                unit: rule.unit.clone(),
                currency: if rule.unit == "reporting_money" {
                    Some(ccy.to_string())
                } else {
                    None
                },
                original_threshold_value: rule.threshold_value,
                original_currency: rule.currency.clone(),
                observed_display: obs_disp,
                threshold_display: thr_disp,
                margin_display: mar_disp,
                missing_reason,
                formula: Some(format!(
                    "max_regret <= {}",
                    format_threshold_val(Some(eff_threshold), &rule.unit, ccy)
                )),
            });
            continue;
        }

        // Resolve target market columns explicitly from `market_col_keys`, `market_run_ids`, or `market_role`.
        let mut target_col_indices: Vec<usize> = Vec::new();
        let mut absent_markets: Vec<&str> = Vec::new();
        for ck in &rule.market_col_keys {
            match cols.iter().position(|c| &c.key == ck) {
                Some(ci) if target_col_indices.contains(&ci) => {}
                Some(ci) => target_col_indices.push(ci),
                None => absent_markets.push(ck),
            }
        }
        for rid in &rule.market_run_ids {
            match grid.iter().find(|(_, r)| &r.run_id == rid) {
                Some(((_, ci), _)) if target_col_indices.contains(ci) => {}
                Some(((_, ci), _)) => target_col_indices.push(*ci),
                None => absent_markets.push(rid),
            }
        }
        if target_col_indices.is_empty() && absent_markets.is_empty() {
            let role = rule.market_role.as_deref().unwrap_or("");
            for ci in 0..cols.len() {
                let col_runs: Vec<&AnalysisRunRecord> = (0..rows.len())
                    .filter_map(|ri| grid.get(&(ri, ci)).copied())
                    .collect();
                let sign = shock_column_regime_sign(&col_runs);
                let matches = match role {
                    "selloff" | "downturn" | "loss" => sign < 0,
                    "rebound" | "rally" | "upside" | "gain" => sign > 0,
                    "all" => true,
                    _ => false,
                };
                if matches {
                    target_col_indices.push(ci);
                }
            }
        }

        let unmatched: Vec<Option<&str>> = if absent_markets.is_empty() {
            target_col_indices
                .is_empty()
                .then_some(None)
                .into_iter()
                .collect()
        } else {
            absent_markets.into_iter().map(Some).collect()
        };
        for absent in unmatched {
            checks.push(ComparisonThresholdCheck {
                rule_id: rule.rule_id.clone(),
                label: rule.label.clone(),
                kind: rule.kind.clone(),
                market_col_key: "__unmatched__".to_string(),
                market_label: if lang == "ja" {
                    "該当市場なし".to_string()
                } else {
                    "No matching market in selected set".to_string()
                },
                baseline_run_id: None,
                alternate_run_id: None,
                status: "not_evaluable".to_string(),
                observed_value: None,
                threshold_value: eff_threshold,
                margin: None,
                unit: rule.unit.clone(),
                currency: if rule.unit == "reporting_money" {
                    Some(ccy.to_string())
                } else {
                    None
                },
                original_threshold_value: rule.threshold_value,
                original_currency: rule.currency.clone(),
                observed_display: "—".to_string(),
                threshold_display: format_threshold_val(Some(eff_threshold), &rule.unit, ccy),
                margin_display: "—".to_string(),
                missing_reason: Some(match (absent, lang) {
                    (Some(id), "ja") => {
                        format!("このルールが指定する市場「{id}」が選択されたケースに含まれていません。")
                    }
                    (Some(id), _) => {
                        format!("The market '{id}' named by this rule is not in the selected cases.")
                    }
                    (None, "ja") => "選択されたケースに対象市場が含まれていません。".to_string(),
                    (None, _) => "No matching market was found in the selected cases.".to_string(),
                }),
                formula: None,
            });
        }

        for ci in target_col_indices {
            let col = &cols[ci];
            let effect = portfolio_effects
                .iter()
                .find(|e| e.row_idx == Some(target_row_idx) && e.col_idx == Some(ci));
            let base_cell = cells.iter().find(|c| c.row_idx == 0 && c.col_idx == ci);
            let alt_cell = cells
                .iter()
                .find(|c| c.row_idx == target_row_idx && c.col_idx == ci);

            if let Some(offer) = alt_cell
                .and_then(|c| c.missing_offer.as_ref())
                .or_else(|| base_cell.and_then(|c| c.missing_offer.as_ref()))
            {
                if !missing_cases.iter().any(|m| {
                    m.parent_run_id == offer.parent_run_id
                        && m.portfolio_source_run_id == offer.portfolio_source_run_id
                }) {
                    missing_cases.push(offer.clone());
                }
            }

            let raw_delta = effect.and_then(|e| {
                if !e.available {
                    return None;
                }
                match rule.unit.as_str() {
                    "reporting_money" => e.delta_reporting,
                    "pct_points" => e.delta_pct.map(|v| v * 100.0),
                    _ => e.delta_pct,
                }
            });
            let raw_abs_pnl = alt_cell.and_then(|c| match rule.unit.as_str() {
                "reporting_money" => c.pnl_reporting,
                "pct_points" => c.pnl_pct.map(|v| v * 100.0),
                _ => c.pnl_pct,
            });

            let (observed, status, margin, formula, missing_reason) = if fx_missing {
                (
                    None,
                    "not_evaluable",
                    None,
                    None,
                    Some("Pinned FX conversion unavailable for threshold currency.".to_string()),
                )
            } else {
                match rule.kind.as_str() {
                    "min_savings" | "min_delta_vs_baseline" => match raw_delta {
                        Some(d) => {
                            let m = clean_zero(d - eff_threshold);
                            let st = if d + 1e-9 >= eff_threshold {
                                "pass"
                            } else {
                                "fail"
                            };
                            let sub = is_sub_minor_nonzero(m, &rule.unit, ccy);
                            let f = effect.and_then(|e| e.formula.clone()).map(|eq| {
                                format!(
                                    "{eq}; observed {} vs min {}",
                                    format_threshold_val_precise(Some(d), &rule.unit, ccy, sub),
                                    format_threshold_val(Some(eff_threshold), &rule.unit, ccy)
                                )
                            });
                            (Some(d), st, Some(m), f, None)
                        }
                        None => (
                            None,
                            "not_evaluable",
                            None,
                            None,
                            Some(missing_cell_reason(base_cell, alt_cell, &col.label, lang)),
                        ),
                    },
                    "max_upside_cost" | "max_drag_vs_baseline" => match raw_delta {
                        Some(d) => {
                            // Upside cost / drag is positive when alternate underperforms baseline (`-d`).
                            let cost = clean_zero((-d).max(0.0));
                            let m = clean_zero(eff_threshold - cost);
                            let st = if cost <= eff_threshold + 1e-9 {
                                "pass"
                            } else {
                                "fail"
                            };
                            let sub = is_sub_minor_nonzero(m, &rule.unit, ccy);
                            let f = effect.and_then(|e| e.formula.clone()).map(|eq| {
                                format!(
                                    "{eq}; upside cost {} vs cap {}",
                                    format_threshold_val_precise(Some(cost), &rule.unit, ccy, sub),
                                    format_threshold_val(Some(eff_threshold), &rule.unit, ccy)
                                )
                            });
                            (Some(cost), st, Some(m), f, None)
                        }
                        None => (
                            None,
                            "not_evaluable",
                            None,
                            None,
                            Some(missing_cell_reason(base_cell, alt_cell, &col.label, lang)),
                        ),
                    },
                    "min_absolute_pnl" => match raw_abs_pnl {
                        Some(v) => {
                            let m = clean_zero(v - eff_threshold);
                            let st = if v + 1e-9 >= eff_threshold {
                                "pass"
                            } else {
                                "fail"
                            };
                            (Some(v), st, Some(m), None, None)
                        }
                        None => (
                            None,
                            "not_evaluable",
                            None,
                            None,
                            Some(missing_cell_reason(base_cell, alt_cell, &col.label, lang)),
                        ),
                    },
                    _ => (
                        None,
                        "not_evaluable",
                        None,
                        None,
                        Some(format!("Unsupported threshold rule kind '{}'.", rule.kind)),
                    ),
                }
            };

            let is_sub_minor = margin.is_some_and(|m| is_sub_minor_nonzero(m, &rule.unit, ccy));
            let obs_disp = format_threshold_val_precise(observed, &rule.unit, ccy, is_sub_minor);
            let thr_disp = format_threshold_val(Some(eff_threshold), &rule.unit, ccy);
            let mar_disp = format_threshold_margin_precise(margin, &rule.unit, ccy, lang);

            if let Some(m) = margin {
                let borderline = if rule.unit == "reporting_money" {
                    let one_unit =
                        convert_amount_via_run_fx(fx_anchor_run, 1.0, "SGD", ccy).unwrap_or(1.0);
                    m.abs() <= one_unit
                } else {
                    m.abs() <= 0.01
                };
                if borderline {
                    borderline_notes.push(if lang == "ja" {
                        format!(
                            "僅差判定（{}）: 実測 {} 対 上限/下限 {}（差 {}、完全精度で評価）。",
                            col.label, obs_disp, thr_disp, mar_disp
                        )
                    } else {
                        format!(
                            "Borderline check ({}): observed {} vs limit {} (exact margin {} at full precision).",
                            col.label, obs_disp, thr_disp, mar_disp
                        )
                    });
                }
            }

            checks.push(ComparisonThresholdCheck {
                rule_id: rule.rule_id.clone(),
                label: rule.label.clone(),
                kind: rule.kind.clone(),
                market_col_key: col.key.clone(),
                market_label: col.label.clone(),
                baseline_run_id: base_cell.and_then(|c| c.run_id.clone()),
                alternate_run_id: alt_cell.and_then(|c| c.run_id.clone()),
                status: status.to_string(),
                observed_value: observed,
                threshold_value: eff_threshold,
                margin,
                unit: rule.unit.clone(),
                currency: if rule.unit == "reporting_money" {
                    Some(ccy.to_string())
                } else {
                    None
                },
                original_threshold_value: rule.threshold_value,
                original_currency: rule.currency.clone(),
                observed_display: obs_disp,
                threshold_display: thr_disp,
                margin_display: mar_disp,
                missing_reason,
                formula,
            });
        }
    }

    let failed_checks_count = checks.iter().filter(|c| c.status == "fail").count();
    let passed_checks_count = checks.iter().filter(|c| c.status == "pass").count();
    let not_evaluable_checks_count = checks
        .iter()
        .filter(|c| c.status == "not_evaluable")
        .count();
    let any_fail = failed_checks_count > 0;
    let any_incomplete =
        (checks.is_empty() && !active_rules.is_empty()) || not_evaluable_checks_count > 0;
    let has_known_failure_with_incomplete_coverage = any_fail && not_evaluable_checks_count > 0;

    let overall_status = if active_rules.is_empty() {
        "none"
    } else if any_fail {
        "fail"
    } else if any_incomplete {
        "incomplete"
    } else {
        "pass"
    };

    let binding_failure_summary = checks.iter().find(|c| c.status == "fail").map(|f| {
        let gap = f
            .margin
            .map(|m| format_precise_abs_gap(m.abs(), &f.unit, ccy, lang))
            .unwrap_or_else(|| "—".to_string());
        if let Some(outcome) = describe_level_limit(f, &gap, lang) {
            outcome
        } else if f.kind == "max_upside_cost" || f.kind == "max_drag_vs_baseline" {
            if lang == "ja" {
                format!(
                    "{}: 利益減少 {} が上限 {} を {} 超過",
                    f.market_label, f.observed_display, f.threshold_display, gap
                )
            } else {
                format!(
                    "{}: upside cost {} exceeded {} cap by {}",
                    f.market_label, f.observed_display, f.threshold_display, gap
                )
            }
        } else if lang == "ja" {
            format!(
                "{}: 実測 {} が下限 {} に {} 未達",
                f.market_label, f.observed_display, f.threshold_display, gap
            )
        } else {
            format!(
                "{}: protected {} missed {} floor by {}",
                f.market_label, f.observed_display, f.threshold_display, gap
            )
        }
    });

    let headline = build_threshold_headline(
        overall_status,
        has_known_failure_with_incomplete_coverage,
        &checks,
        &missing_cases,
        eval_ctx.limit_changes,
        ccy,
        lang,
    );

    ComparisonThresholdEvaluation {
        overall_status: overall_status.to_string(),
        headline,
        reference_portfolio_label: ref_port_label,
        alternate_portfolio_label: alt_port_label,
        rules: active_rules,
        checks,
        missing_cases,
        currency: ccy.to_string(),
        base_threshold_currency,
        borderline_notes,
        failed_checks_count,
        passed_checks_count,
        not_evaluable_checks_count,
        has_known_failure_with_incomplete_coverage,
        binding_failure_summary,
        limit_changes: eval_ctx.limit_changes.to_vec(),
        settings_version: eval_ctx.settings_version.max(1),
        is_preview: eval_ctx.is_preview,
        can_undo: eval_ctx.can_undo,
    }
}

fn missing_cell_reason(
    base_cell: Option<&ComparisonMatrixCell>,
    alt_cell: Option<&ComparisonMatrixCell>,
    market_label: &str,
    lang: &str,
) -> String {
    if alt_cell.map(|c| c.status.as_str()) == Some("missing") {
        let lbl = alt_cell
            .and_then(|c| c.missing_offer.as_ref().map(|o| o.label.as_str()))
            .unwrap_or(market_label);
        return if lang == "ja" {
            format!("「{lbl}」が未計算のため判定できません（新規計算は自動実行していません）。")
        } else {
            format!("Missing case ({lbl}); cannot evaluate threshold without running it (no new run created).")
        };
    }
    if base_cell.map(|c| c.status.as_str()) == Some("missing") {
        return if lang == "ja" {
            format!("{market_label} の基準ポートフォリオケースが未計算です。")
        } else {
            format!("Missing reference portfolio case under {market_label}.")
        };
    }
    if lang == "ja" {
        format!("{market_label} の損益またはNAVが不足しているため判定できません。")
    } else {
        format!("Missing P&L, NAV, or conflicting duplicate under {market_label}.")
    }
}

fn currency_symbol(ccy: &str) -> &'static str {
    match ccy.trim().to_ascii_uppercase().as_str() {
        "JPY" => "¥",
        "SGD" => "S$",
        "HKD" => "HK$",
        "EUR" => "€",
        "GBP" => "£",
        "CAD" => "C$",
        "AUD" => "A$",
        "CHF" => "CHF ",
        _ => "$",
    }
}

fn minor_unit_for_ccy(ccy: &str) -> f64 {
    if ccy.eq_ignore_ascii_case("JPY") {
        1.0
    } else {
        0.01
    }
}

pub fn is_sub_minor_nonzero(val: f64, unit: &str, ccy: &str) -> bool {
    if unit != "reporting_money" {
        return false;
    }
    let abs_v = val.abs();
    let minor = minor_unit_for_ccy(ccy);
    abs_v > 1e-12 && abs_v < minor * 0.5
}

pub fn format_money_4dp(val: f64, ccy: &str) -> String {
    let sym = currency_symbol(ccy);
    let abs_v = val.abs();
    let sign = if val < -1e-12 { "-" } else { "" };
    if ccy.eq_ignore_ascii_case("JPY") {
        let int_part = abs_v.floor() as u64;
        let frac = format!("{:.2}", abs_v - (int_part as f64));
        let frac_tail = frac.strip_prefix('0').unwrap_or(".00");
        format!("{sign}{sym}{}{frac_tail}", format_with_commas(int_part))
    } else {
        let int_part = abs_v.floor() as u64;
        let frac = format!("{:.4}", abs_v - (int_part as f64));
        let frac_tail = frac.strip_prefix('0').unwrap_or(".0000");
        format!("{sign}{sym}{}{frac_tail}", format_with_commas(int_part))
    }
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_threshold_val(val: Option<f64>, unit: &str, ccy: &str) -> String {
    match val {
        None => "—".to_string(),
        Some(v) => match unit {
            "reporting_money" => format_money(v, ccy),
            "pct_points" => format!("{v:.4} pp"),
            _ => format!("{:.4}%", v * 100.0),
        },
    }
}

pub fn format_threshold_val_precise(
    val: Option<f64>,
    unit: &str,
    ccy: &str,
    extra_precision: bool,
) -> String {
    match val {
        None => "—".to_string(),
        Some(v) => match unit {
            "reporting_money" if extra_precision => format_money_4dp(v, ccy),
            "reporting_money" => format_money(v, ccy),
            "pct_points" => format!("{v:.4} pp"),
            _ => format!("{:.4}%", v * 100.0),
        },
    }
}

pub fn format_precise_abs_gap(abs_val: f64, unit: &str, ccy: &str, lang: &str) -> String {
    if unit == "reporting_money" && is_sub_minor_nonzero(abs_val, unit, ccy) {
        let one_minor = format_money(minor_unit_for_ccy(ccy), ccy);
        let exact = format_money_4dp(abs_val, ccy);
        if lang == "ja" {
            format!("{one_minor}未満（{exact}）")
        } else {
            format!("less than {one_minor} ({exact})")
        }
    } else {
        format_threshold_val(Some(abs_val), unit, ccy)
    }
}

pub fn format_threshold_margin_precise(
    val: Option<f64>,
    unit: &str,
    ccy: &str,
    lang: &str,
) -> String {
    match val {
        None => "—".to_string(),
        Some(v) => {
            if unit == "reporting_money" && is_sub_minor_nonzero(v, unit, ccy) {
                let one_minor = format_money(minor_unit_for_ccy(ccy), ccy);
                let exact = format_money_4dp(v.abs(), ccy);
                let sign = if v < 0.0 { "-" } else { "+" };
                if lang == "ja" {
                    format!("{sign}{one_minor}未満（{sign}{exact}）")
                } else {
                    format!("{sign}<{one_minor} ({sign}{exact})")
                }
            } else {
                match unit {
                    "reporting_money" => format_signed_money(v, ccy),
                    "pct_points" => format!("{v:+.4} pp"),
                    _ => format!("{:+.4} pp", v * 100.0),
                }
            }
        }
    }
}

fn format_limit_changes_clause(changes: &[ThresholdRuleChangeSummary], lang: &str) -> String {
    let edits: Vec<&ThresholdRuleChangeSummary> =
        changes.iter().filter(|c| c.action != "unchanged").collect();
    if edits.is_empty() {
        return String::new();
    }
    let unchanged: Vec<&ThresholdRuleChangeSummary> =
        changes.iter().filter(|c| c.action == "unchanged").collect();
    let edit_parts: Vec<String> = edits
        .iter()
        .map(|c| match c.action.as_str() {
            "updated" => format!(
                "{} {} → {}",
                c.label,
                c.before_display.as_deref().unwrap_or("—"),
                c.after_display.as_deref().unwrap_or("—")
            ),
            "added" => format!("+{} {}", c.label, c.after_display.as_deref().unwrap_or("—")),
            "removed" | "cleared" => {
                if lang == "ja" {
                    format!(
                        "{}（{}）を削除",
                        c.label,
                        c.before_display.as_deref().unwrap_or("—")
                    )
                } else {
                    format!(
                        "removed {} ({})",
                        c.label,
                        c.before_display.as_deref().unwrap_or("—")
                    )
                }
            }
            _ => c.label.clone(),
        })
        .collect();
    let kept_note = if !unchanged.is_empty() {
        let kept_parts: Vec<String> = unchanged
            .iter()
            .map(|c| format!("{} {}", c.label, c.after_display.as_deref().unwrap_or("—")))
            .collect();
        if lang == "ja" {
            format!("（維持: {}）", kept_parts.join("・"))
        } else {
            format!(" (unchanged: {})", kept_parts.join(", "))
        }
    } else {
        String::new()
    };
    if lang == "ja" {
        format!(" 更新された条件: {}{kept_note}。", edit_parts.join("・"))
    } else {
        format!(" Updated limit: {}{kept_note}.", edit_parts.join("; "))
    }
}

/// Outcome of a limit on a level (regret cap, P&L floor) rather than on loss avoided or upside
/// given up; `None` for the kinds the caller words itself.
fn describe_level_limit(c: &ComparisonThresholdCheck, gap: &str, lang: &str) -> Option<String> {
    let (observed, limit) = (&c.observed_display, &c.threshold_display);
    let passed = c.status == "pass";
    Some(match (c.kind.as_str(), lang == "ja", passed) {
        ("max_regret", true, true) => {
            format!("市場横断の最大リグレットは {observed} で、上限 {limit} 以内です（余裕 {gap}）")
        }
        ("max_regret", true, false) => {
            format!("市場横断の最大リグレットは {observed} で、上限 {limit} を {gap} 超えました")
        }
        ("max_regret", false, true) => format!(
            "The largest regret across markets was {observed}, within your {limit} cap by {gap}"
        ),
        ("max_regret", false, false) => format!(
            "The largest regret across markets was {observed}, exceeding your {limit} cap by {gap}"
        ),
        ("min_absolute_pnl", true, true) => format!(
            "{}の損益は {observed} で、下限 {limit} を {gap} 上回りました",
            c.market_label
        ),
        ("min_absolute_pnl", true, false) => format!(
            "{}の損益は {observed} で、下限 {limit} を {gap} 下回りました",
            c.market_label
        ),
        ("min_absolute_pnl", false, true) => format!(
            "P&L under {} was {observed}, above your {limit} floor by {gap}",
            c.market_label
        ),
        ("min_absolute_pnl", false, false) => format!(
            "P&L under {} was {observed}, below your {limit} floor by {gap}",
            c.market_label
        ),
        _ => return None,
    })
}

fn build_threshold_headline(
    overall_status: &str,
    has_known_failure_with_incomplete_coverage: bool,
    checks: &[ComparisonThresholdCheck],
    missing_cases: &[MissingCaseOffer],
    limit_changes: &[ThresholdRuleChangeSummary],
    ccy: &str,
    lang: &str,
) -> String {
    let change_clause = format_limit_changes_clause(limit_changes, lang);
    if overall_status == "none" {
        return if lang == "ja" {
            format!("有効なユーザー条件はすべて解除されました。{change_clause}")
        } else {
            format!("All user-defined limits have been cleared.{change_clause}")
        };
    }

    let savings_checks: Vec<&ComparisonThresholdCheck> = checks
        .iter()
        .filter(|c| c.kind == "min_savings" || c.kind == "min_delta_vs_baseline")
        .collect();
    let savings_vals: Vec<String> = savings_checks
        .iter()
        .filter(|c| c.observed_value.is_some())
        .map(|c| c.observed_display.clone())
        .collect();
    let upside_checks: Vec<&ComparisonThresholdCheck> = checks
        .iter()
        .filter(|c| c.kind == "max_upside_cost" || c.kind == "max_drag_vs_baseline")
        .collect();
    let failed_checks: Vec<&ComparisonThresholdCheck> =
        checks.iter().filter(|c| c.status == "fail").collect();
    let incomplete_checks: Vec<&ComparisonThresholdCheck> = checks
        .iter()
        .filter(|c| c.status == "not_evaluable")
        .collect();

    if overall_status == "incomplete" {
        let miss_lbl = missing_cases
            .first()
            .map(|m| m.label.as_str())
            .or_else(|| incomplete_checks.first().map(|c| c.market_label.as_str()))
            .unwrap_or("missing case");
        if lang == "ja" {
            let sav_part = if !savings_vals.is_empty() {
                format!(
                    "算出済みの下落シナリオではそれぞれ {} の損失を抑えましたが、",
                    savings_vals.join("・")
                )
            } else {
                String::new()
            };
            return format!(
                "カバレッジ不完全。{sav_part}不足しているケース（{miss_lbl}）が未計算のため条件判定できません（新規計算は自動実行していません）。{change_clause}"
            );
        }
        let sav_part = if !savings_vals.is_empty() {
            format!(
                " Available sell-off cases avoided {} of losses.",
                savings_vals.join(" and ")
            )
        } else {
            String::new()
        };
        return format!(
            "Incomplete coverage.{sav_part} Missing case ({miss_lbl}) is not in the selected set, so the limit check cannot pass (no new run created).{change_clause}"
        );
    }

    if overall_status == "fail" {
        let incomplete_tail = if has_known_failure_with_incomplete_coverage {
            let miss_lbl = missing_cases
                .first()
                .map(|m| m.label.as_str())
                .or_else(|| incomplete_checks.first().map(|c| c.market_label.as_str()))
                .unwrap_or("missing case");
            if lang == "ja" {
                format!(
                    " なお {} 件のチェック（{}）も未計算のためカバレッジ不完全です。",
                    incomplete_checks.len(),
                    miss_lbl
                )
            } else {
                format!(" Coverage is also incomplete: {} check(s) could not be evaluated due to missing case ({miss_lbl}).", incomplete_checks.len())
            }
        } else {
            String::new()
        };

        // Case A: Multiple checks failed (e.g. Phase 78 Turn 1: edited sell-off missed S$690 floor AND rebound exceeded S$300 cap).
        if failed_checks.len() > 1 {
            let fail_details: Vec<String> = failed_checks
                .iter()
                .map(|f| {
                    let gap = f
                        .margin
                        .map(|m| format_precise_abs_gap(m.abs(), &f.unit, ccy, lang))
                        .unwrap_or_else(|| "—".to_string());
                    if let Some(outcome) = describe_level_limit(f, &gap, lang) {
                        outcome
                    } else if f.kind == "max_upside_cost" || f.kind == "max_drag_vs_baseline" {
                        if lang == "ja" {
                            format!(
                                "{}では {} の利益を失い上限 {} を {} 超過",
                                f.market_label, f.observed_display, f.threshold_display, gap
                            )
                        } else {
                            format!(
                                "{} gave up {} of rebound gain (exceeding your {} cap by {})",
                                f.market_label, f.observed_display, f.threshold_display, gap
                            )
                        }
                    } else if lang == "ja" {
                        format!(
                            "{}では損失抑制が {} にとどまり下限 {} を {} 未達",
                            f.market_label, f.observed_display, f.threshold_display, gap
                        )
                    } else {
                        format!(
                            "{} protected {} (missing your {} floor by {})",
                            f.market_label, f.observed_display, f.threshold_display, gap
                        )
                    }
                })
                .collect();
            let pass_details: Vec<String> = checks
                .iter()
                .filter(|c| c.status == "pass")
                .map(|p| {
                    if lang == "ja" {
                        format!(
                            "{}は {}（余裕 {}）",
                            p.market_label, p.observed_display, p.margin_display
                        )
                    } else {
                        format!(
                            "{} cleared at {} ({})",
                            p.market_label, p.observed_display, p.margin_display
                        )
                    }
                })
                .collect();
            let pass_tail = if pass_details.is_empty() {
                String::new()
            } else if lang == "ja" {
                format!(" 適合: {}。", pass_details.join("・"))
            } else {
                format!(" Passed: {}.", pass_details.join("; "))
            };
            let prefix = if has_known_failure_with_incomplete_coverage {
                if lang == "ja" {
                    "いいえ（不適合かつカバレッジ不完全）。"
                } else {
                    "No (known failure with incomplete coverage)."
                }
            } else if lang == "ja" {
                "いいえ。"
            } else {
                "No."
            };
            return if lang == "ja" {
                format!(
                    "{prefix}{}件中{}件の条件を満たしていません: {}。{pass_tail}{incomplete_tail}{change_clause}",
                    checks.len(),
                    failed_checks.len(),
                    fail_details.join("、")
                )
            } else {
                format!(
                    "{prefix} {} of {} checks failed: {}.{}{incomplete_tail}{change_clause}",
                    failed_checks.len(),
                    checks.len(),
                    fail_details.join("; "),
                    pass_tail
                )
            };
        }

        // Case B: Exactly ONE check failed — preserve crisp Phase 77 phrasing when ONLY rebound cap failed,
        // and lead clearly with the binding floor failure + all passing checks when a sell-off floor failed!
        let only_fail = failed_checks[0];
        let gap = only_fail
            .margin
            .map(|m| format_precise_abs_gap(m.abs(), &only_fail.unit, ccy, lang))
            .unwrap_or_else(|| "—".to_string());

        if (only_fail.kind == "max_upside_cost" || only_fail.kind == "max_drag_vs_baseline")
            && !has_known_failure_with_incomplete_coverage
        {
            if lang == "ja" {
                let sav_clause = if !savings_vals.is_empty() {
                    format!(
                        "この縮小案は下落シナリオでそれぞれ {} の損失を抑えました。",
                        savings_vals.join("と")
                    )
                } else {
                    String::new()
                };
                return format!(
                    "いいえ。{sav_clause}しかし反発シナリオでは {} の利益を失い、上限（{}）を {} 超過しました。{change_clause}",
                    only_fail.observed_display, only_fail.threshold_display, gap
                );
            }
            let sav_clause = if !savings_vals.is_empty() {
                format!(
                    " The trim avoided {} of losses.",
                    savings_vals.join(" and ")
                )
            } else {
                String::new()
            };
            return format!(
                "No.{sav_clause} It gave up {} of the rebound gain, exceeding your limit by {}.{}",
                only_fail.observed_display, gap, change_clause
            );
        }

        let pass_summary: Vec<String> = checks
            .iter()
            .filter(|c| c.status == "pass")
            .map(|p| {
                let gap = p
                    .margin
                    .map(|m| format_precise_abs_gap(m.abs(), &p.unit, ccy, lang))
                    .unwrap_or_else(|| "—".to_string());
                if let Some(outcome) = describe_level_limit(p, &gap, lang) {
                    outcome
                } else if p.kind == "max_upside_cost" || p.kind == "max_drag_vs_baseline" {
                    if lang == "ja" {
                        format!(
                            "{}の利益減少は {}（上限 {} に対し余裕 {}）",
                            p.market_label,
                            p.observed_display,
                            p.threshold_display,
                            p.margin_display
                        )
                    } else {
                        format!(
                            "{} cost {} (within your {} cap by {})",
                            p.market_label,
                            p.observed_display,
                            p.threshold_display,
                            p.margin
                                .map(|m| format_precise_abs_gap(m.abs(), &p.unit, ccy, lang))
                                .unwrap_or_else(|| p.margin_display.clone())
                        )
                    }
                } else if lang == "ja" {
                    format!(
                        "{}は {} の損失を抑制（下限を {} 上回る）",
                        p.market_label,
                        p.observed_display,
                        p.margin
                            .map(|m| format_precise_abs_gap(m.abs(), &p.unit, ccy, lang))
                            .unwrap_or_else(|| p.margin_display.clone())
                    )
                } else {
                    format!(
                        "{} protected {} (clearing the floor by {})",
                        p.market_label,
                        p.observed_display,
                        p.margin
                            .map(|m| format_precise_abs_gap(m.abs(), &p.unit, ccy, lang))
                            .unwrap_or_else(|| p.margin_display.clone())
                    )
                }
            })
            .collect();
        let pass_clause = if pass_summary.is_empty() {
            String::new()
        } else if lang == "ja" {
            format!(" なお {}。", pass_summary.join("、"))
        } else {
            format!(" Meanwhile, {}.", pass_summary.join("; "))
        };
        let prefix = if has_known_failure_with_incomplete_coverage {
            if lang == "ja" {
                "いいえ（不適合かつカバレッジ不完全）。"
            } else {
                "No (known failure with incomplete coverage)."
            }
        } else if lang == "ja" {
            "いいえ。"
        } else {
            "No."
        };
        if let Some(outcome) = describe_level_limit(only_fail, &gap, lang) {
            return if lang == "ja" {
                format!("{prefix}{outcome}。{pass_clause}{incomplete_tail}{change_clause}")
            } else {
                format!("{prefix} {outcome}.{pass_clause}{incomplete_tail}{change_clause}")
            };
        }
        return if lang == "ja" {
            format!(
                "{prefix}{} は実測 {} で下限 {} を {} 下回りました。{pass_clause}{incomplete_tail}{change_clause}",
                only_fail.market_label,
                only_fail.observed_display,
                only_fail.threshold_display,
                gap
            )
        } else {
            format!(
                "{prefix} Under {}, the change protected {}, missing your {} floor by {}.{}{incomplete_tail}{change_clause}",
                only_fail.market_label,
                only_fail.observed_display,
                only_fail.threshold_display,
                gap,
                pass_clause
            )
        };
    }

    // Pass!
    if !savings_vals.is_empty() && !upside_checks.is_empty() {
        let up = upside_checks[0];
        if lang == "ja" {
            return format!(
                "はい。この縮小案は下落シナリオでそれぞれ {} の損失を抑え、反発シナリオで失う利益も {} に収まり上限（{}）を満たしました（余裕 {}）。{change_clause}",
                savings_vals.join("と"),
                up.observed_display,
                up.threshold_display,
                up.margin_display
            );
        }
        return format!(
            "Yes. The trim avoided {} of losses and gave up {} of the rebound gain, within your {} limit (margin {}).{}",
            savings_vals.join(" and "),
            up.observed_display,
            up.threshold_display,
            up.margin_display,
            change_clause
        );
    }
    if lang == "ja" {
        format!(
            "はい。指定された全 {} 件の条件を満たしました。{change_clause}",
            checks.len()
        )
    } else {
        format!(
            "Yes. All {} user-defined limit checks passed.{change_clause}",
            checks.len()
        )
    }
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

/// Format a crisp direct-answer headline + dynamic R×C Portfolio × Market matrix,
/// cross-market portfolio summary (wins/ties/losses/max regret), optional threshold table,
/// and ranked case table in EN or JA — completely sign-aware and never hardcoding 2 columns or 4 cases!
pub fn build_multi_case_headline_markdown(
    matrix: Option<&ComparisonMatrixView>,
    ranking: Option<&ComparisonRankingSummary>,
    comparison_mode: &str,
    asks_why_interaction: bool,
    ccy: &str,
    lang: &str,
) -> String {
    let mut md = String::new();
    let is_matrix_mode = comparison_mode == "matrix" || comparison_mode == "matrix_2x2";

    // Lead with the user's explicit threshold verdict when present!
    if let Some(te) = matrix.and_then(|m| m.threshold_evaluation.as_deref()) {
        md.push_str(&format!("**{}**\n\n", te.headline));
        let changed_limits: Vec<&ThresholdRuleChangeSummary> = te
            .limit_changes
            .iter()
            .filter(|c| c.action != "unchanged")
            .collect();
        if !changed_limits.is_empty() {
            let state_badge = if te.is_preview {
                if lang == "ja" {
                    format!("プレビュー（未保存 · 基準 v{}）", te.settings_version)
                } else {
                    format!("Preview (unsaved · based on v{})", te.settings_version)
                }
            } else if lang == "ja" {
                format!("保存済み設定 v{}", te.settings_version)
            } else {
                format!("Saved limits v{}", te.settings_version)
            };
            let parts: Vec<String> = changed_limits
                .iter()
                .map(|c| match c.action.as_str() {
                    "updated" => format!(
                        "{}: {} → {}",
                        c.label,
                        c.before_display.as_deref().unwrap_or("—"),
                        c.after_display.as_deref().unwrap_or("—")
                    ),
                    "added" => format!(
                        "+{}: {}",
                        c.label,
                        c.after_display.as_deref().unwrap_or("—")
                    ),
                    _ => format!(
                        "-{}: {}",
                        c.label,
                        c.before_display.as_deref().unwrap_or("—")
                    ),
                })
                .collect();
            md.push_str(&format!("- **{state_badge}:** {}\n\n", parts.join(" · ")));
        }
        if !te.checks.is_empty() {
            if lang == "ja" {
                md.push_str(&format!(
                    "| 市場シナリオ | 実測値 ({ccy}) | ユーザー条件 ({ccy}) | 余裕 / 超過 | 判定 |\n| --- | ---: | ---: | ---: | --- |\n"
                ));
            } else {
                md.push_str(&format!(
                    "| Market | Observed ({ccy}) | Your Limit ({ccy}) | Margin | Verdict |\n| --- | ---: | ---: | ---: | --- |\n"
                ));
            }
            for chk in &te.checks {
                let st_lbl = match (chk.status.as_str(), lang == "ja") {
                    ("pass", true) => "適合",
                    ("pass", false) => "Pass",
                    ("fail", true) => "超過/未達",
                    ("fail", false) => "Fail",
                    (_, true) => "判定不可（欠落）",
                    (_, false) => "Incomplete",
                };
                md.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    chk.market_label,
                    chk.observed_display,
                    chk.threshold_display,
                    chk.margin_display,
                    st_lbl
                ));
            }
            md.push('\n');
        }
        for note in &te.borderline_notes {
            md.push_str(&format!("- {note}\n"));
        }
        if !te.missing_cases.is_empty() {
            for offer in &te.missing_cases {
                if lang == "ja" {
                    md.push_str(&format!(
                        "- **不足ケース（$0・未実行）:** `{}`（ショック親 `{}`・ポートフォリオ `{}`・差分 `{}`・ロック `[{}]`）\n",
                        offer.label,
                        offer.parent_run_id,
                        offer.portfolio_source_run_id,
                        offer.position_diff_summary,
                        offer.preserved_locks.join(", ")
                    ));
                } else {
                    md.push_str(&format!(
                        "- **Missing case ($0, not run automatically):** `{}` — parent `{}`, portfolio `{}`, diff `{}`, locks `[{}]`.\n",
                        offer.label,
                        offer.parent_run_id,
                        offer.portfolio_source_run_id,
                        offer.position_diff_summary,
                        offer.preserved_locks.join(", ")
                    ));
                }
            }
        }
        md.push('\n');
    }

    if asks_why_interaction {
        if let Some(m) = matrix {
            for inter in &m.interactions {
                md.push_str(&inter.explanation_markdown);
                md.push_str("\n\n");
            }
        }
    }

    if is_matrix_mode {
        if let Some(m) = matrix {
            let present_cases = m.cells.iter().filter(|c| c.status == "present").count();
            if m.threshold_evaluation.is_none() {
                if m.missing_cells_count == 0 && m.conflicting_duplicates.is_empty() {
                    if lang == "ja" {
                        md.push_str(&format!(
                            "**マッチ比較の結論（{ccy}・全{present_cases}ケース・{}×{}）:**\n",
                            m.rows.len(),
                            m.cols.len()
                        ));
                    } else {
                        md.push_str(&format!(
                            "**Matched Comparison ({ccy} · {present_cases} selected cases · {}×{}):**\n",
                            m.rows.len(),
                            m.cols.len()
                        ));
                    }
                } else if lang == "ja" {
                    md.push_str(&format!(
                        "**部分マッチ比較（{ccy}・一致 {present_cases} 件・未計算 {} 件・競合 {} 件）:** 利用可能な組み合わせのみ比較しています。\n",
                        m.missing_cells_count,
                        m.conflicting_duplicates.len()
                    ));
                } else {
                    md.push_str(&format!(
                        "**Partial Matched Comparison ({ccy} · {present_cases} present, {} missing, {} conflicting):** Showing comparable pairs and marking missing/conflicting cells unavailable.\n",
                        m.missing_cells_count,
                        m.conflicting_duplicates.len()
                    ));
                }
            }

            // Signed per-market portfolio effects (NEVER unconditional "helped" / "改善"!)
            for pe in &m.portfolio_effects_by_col {
                md.push_str(&format!("- {}\n", pe.explanation));
            }
            // Signed shock-change effects (separate)
            for se in &m.shock_effects_by_row {
                if se.available && se.col_idx == Some(1) {
                    md.push_str(&format!("- {}\n", se.explanation));
                }
            }
            // Interactions (keep downturn-to-downturn & downturn-to-rebound cleanly separated!)
            if !asks_why_interaction {
                for inter in &m.interactions {
                    md.push_str(&format!("- {}\n", inter.explanation_markdown));
                    if inter.col0_idx == Some(0) && inter.col1_idx == Some(1) {
                        let comb_s = inter
                            .combined_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format_signed_pp(inter.combined_pct));
                        let t0_s = inter
                            .trim_under_col0_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format_signed_pp(inter.trim_under_col0_pct));
                        let s0_s = inter
                            .shock_under_row0_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format_signed_pp(inter.shock_under_row0_pct));
                        let int_s = inter
                            .delta_reporting
                            .map(|v| format_signed_money(v, ccy))
                            .unwrap_or_else(|| format_signed_pp(inter.delta_pct));
                        if lang == "ja" {
                            md.push_str(&format!(
                                "- **複合変化（別指標）:** **{comb_s}**（配分効果 {t0_s} + 市場効果 {s0_s} + 交互作用 {int_s}）。\n"
                            ));
                        } else {
                            md.push_str(&format!(
                                "- **Combined change (separate result):** **{comb_s}** (allocation {t0_s} + market {s0_s} + interaction {int_s}).\n"
                            ));
                        }
                    }
                }
            }

            for cell in &m.cells {
                if let Some(offer) = &cell.missing_offer {
                    if m.threshold_evaluation.as_ref().is_some_and(|te| {
                        te.missing_cases.iter().any(|o| {
                            o.parent_run_id == offer.parent_run_id
                                && o.portfolio_source_run_id == offer.portfolio_source_run_id
                        })
                    }) {
                        continue;
                    }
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

            // Dynamic R×C Portfolio × Market Markdown table (handles 2, 3, or N columns cleanly!)
            let mut hdr = format!("| {}", m.row_dimension_label);
            let mut sep = "| ---".to_string();
            for c in &m.cols {
                hdr.push_str(&format!(" | {}", c.label));
                sep.push_str(" | ---:");
            }
            hdr.push_str(" |\n");
            sep.push_str(" |\n");
            md.push_str(&hdr);
            md.push_str(&sep);
            for (ri, r_entry) in m.rows.iter().enumerate() {
                let mut row_line = format!("| {}", r_entry.label);
                for ci in 0..m.cols.len() {
                    let cell_str = m
                        .cells
                        .iter()
                        .find(|c| c.row_idx == ri && c.col_idx == ci)
                        .map(|c| {
                            if c.status == "missing" {
                                if lang == "ja" {
                                    "未計算".to_string()
                                } else {
                                    "Missing".to_string()
                                }
                            } else if c.status == "conflict" {
                                if lang == "ja" {
                                    "競合".to_string()
                                } else {
                                    "Conflict".to_string()
                                }
                            } else if let (Some(rep), Some(pct)) = (c.pnl_reporting, c.pnl_pct) {
                                format!(
                                    "{} ({})",
                                    format_signed_money(rep, ccy),
                                    format_signed_pct(pct)
                                )
                            } else if let Some(pct) = c.pnl_pct {
                                format_signed_pct(pct)
                            } else {
                                "—".to_string()
                            }
                        })
                        .unwrap_or_else(|| "—".to_string());
                    row_line.push_str(&format!(" | {cell_str}"));
                }
                row_line.push_str(" |\n");
                md.push_str(&row_line);
            }
            md.push('\n');

            // Portfolio-level cross-market summary (separate from individual case ranking!)
            if !m.portfolio_summaries.is_empty() {
                if let Some(ref dom) = m.dominance_summary {
                    md.push_str(&format!(
                        "**{}** {dom}\n\n",
                        if lang == "ja" {
                            "市場横断サマリー:"
                        } else {
                            "Cross-Market Summary:"
                        }
                    ));
                }
            }
        }
    }

    if let Some(rk) = ranking {
        if comparison_mode == "multi_case" || is_matrix_mode {
            if let Some(winner_row) = rk.rows.first() {
                if winner_row.pnl_pct.is_some() {
                    // Cases rank on % of NAV; with different NAVs the money gap can point the other way.
                    let lead_s = rk
                        .lead_over_runner_up_reporting
                        .filter(|v| rk.lead_over_runner_up_pct.is_none_or(|p| p * v >= 0.0))
                        .map(|v| format_money(v.abs(), ccy))
                        .or_else(|| {
                            rk.lead_over_runner_up_pct
                                .map(|v| format!("{:.4} pp", v.abs() * 100.0))
                        })
                        .unwrap_or_else(|| "0".to_string());
                    let winner_is_gain = winner_row.pnl_pct.is_some_and(|v| v > 1e-9);
                    let winner_val_s = winner_row
                        .pnl_reporting
                        .map(|v| format_signed_money(v, ccy))
                        .or_else(|| winner_row.pnl_pct.map(format_signed_pct))
                        .unwrap_or_else(|| "—".to_string());

                    if rk.has_tie_for_first {
                        if lang == "ja" {
                            md.push_str(&format!(
                                "**個別ケース順位（同率1位 · {ccy}）:** {} 件が {winner_val_s} で同率1位です。\n",
                                rk.tied_winner_ids.len()
                            ));
                        } else {
                            md.push_str(&format!(
                                "**Individual Case Ranking (Tie for 1st · {ccy}):** {} cases are tied at {winner_val_s}.\n",
                                rk.tied_winner_ids.len()
                            ));
                        }
                    } else if let Some(ru_lbl) = &rk.runner_up_label {
                        let ru_row = rk.rows.get(1);
                        let ru_val_s = ru_row
                            .and_then(|r| r.pnl_reporting)
                            .map(|v| format_signed_money(v, ccy))
                            .or_else(|| ru_row.and_then(|r| r.pnl_pct).map(format_signed_pct))
                            .unwrap_or_else(|| "—".to_string());
                        if rk.metric == "largest_loss" {
                            let worst_loses = winner_row.pnl_pct.is_some_and(|v| v < 0.0);
                            let (n, lbl) = (rk.case_count, &rk.winner_label);
                            let diff = &rk.winner_vs_runner_up_diff_summary;
                            md.push_str(&match (lang == "ja", worst_loses) {
                                (true, true) => format!(
                                    "**損失が最も大きいケース（{ccy}・全{n}ケース）:** **{lbl}**（{winner_val_s}）。次に損失が大きい **{ru_lbl}**（{ru_val_s}）との差は **{lead_s}** です。{diff}\n"
                                ),
                                (true, false) => format!(
                                    "**損失となったケースはありません（{ccy}・全{n}ケース）:** 損益が最も低いのは **{lbl}**（{winner_val_s}）で、次に低い **{ru_lbl}**（{ru_val_s}）との差は **{lead_s}** です。{diff}\n"
                                ),
                                (false, true) => format!(
                                    "**Largest loss ({ccy} · {n} cases):** **{lbl}** ({winner_val_s}), worse than the next case **{ru_lbl}** ({ru_val_s}) by **{lead_s}**. {diff}\n"
                                ),
                                (false, false) => format!(
                                    "**No case loses money ({ccy} · {n} cases):** the lowest result is **{lbl}** ({winner_val_s}), below the next case **{ru_lbl}** ({ru_val_s}) by **{lead_s}**. {diff}\n"
                                ),
                            });
                        } else if lang == "ja" {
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
        }
    }

    md
}
