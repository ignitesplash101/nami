//! Phase 78–79: Authoritative deterministic feasible-position-sizing solver across matched scenarios.
//!
//! Answers:
//! - "What is the smallest change that meets all my limits?"
//! - "What is the smallest whole-share change that meets all my limits after fees, which accounts
//!   can supply it, and why do the neighboring sizes fail?"
//!
//! Strict invariants:
//! - Never guesses linearity without verifying single-holding transfer + zero modeled proceeds
//!   return + exact additive `by_ticker_total` consistency.
//! - Never fabricates share quantities or mark prices on weight-only books or missing-mark books.
//! - Enforces exact step-grid alignment, per-account locks/exclusions, mixed lot sizes, and
//!   explicit fees on EVERY candidate (including manual previews and disconnected feasible sets).
//! - Never hides explicit fees by renormalizing weights: against unchanged initial wealth, each
//!   mutually exclusive scenario deducts `total_fee_reporting` exactly once.
//! - Evaluates `max_regret` against the FULL agreed comparison universe (all rows in the matrix),
//!   and fails closed on any unknown or unevaluable active threshold rule.
//! - Never auto-applies relaxations, never silently substitutes an off-step/invalid preview with
//!   a different size, and never places trades.

use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisRunRecord, ComparisonMatrixView, ComparisonThresholdRule, MultiMarketChildPlan,
    MultiMarketTestOffer, PositionSizingPreconditionCheck, PositionSizingRequest,
    PositionSizingResult, SizingAccountLeg, SizingCandidatePoint, SizingConstraintBound,
    SizingFeeSummary, SizingInterval, SizingMarketEffect, SizingRelaxationSuggestion,
};
use nami_core::portfolio::is_usd_cash_ticker;
use nami_core::wealth::{LiquidityTier, PositionInputMode};
use sha2::{Digest, Sha256};

use crate::format::{format_money, format_signed_money};
use crate::matrix::{
    convert_amount_via_run_fx, format_money_4dp, format_precise_abs_gap,
    format_threshold_margin_precise, format_threshold_val, localize_threshold_rule_label,
    run_by_ticker_total, run_nav_in_ccy, run_total_pnl, shocks_economically_equal,
};

/// Hard cap on discrete DP states so unbounded searches cannot hang and always disclose coverage.
const MAX_DP_STATES: usize = 50_000;
/// Hard cap on inner DP transitions (work budget) so multi-account searches stay bounded in CPU too.
const MAX_DP_TRANSITIONS: usize = 2_000_000;
/// Cap on enumerated discrete grid points stored in `feasible_sizes` for continuous/percent modes.
const MAX_ENUMERATED_SIZES: usize = 500;

fn clean_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 {
        0.0
    } else {
        v
    }
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn checked_lcm_u64(a: u64, b: u64) -> Option<u64> {
    if a == 0 || b == 0 {
        return Some(0);
    }
    let g = gcd_u64(a, b);
    (a / g).checked_mul(b)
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
    clean_zero(((steps * inc) * 1e10).round() / 1e10)
}

fn increment_decimals(inc: f64) -> usize {
    if !inc.is_finite() || inc <= 0.0 {
        return 2;
    }
    for d in 0..=6_usize {
        let scaled = inc * 10_f64.powi(d as i32);
        if (scaled - scaled.round()).abs() <= 1e-6 {
            return d;
        }
    }
    4
}

fn is_on_step_grid(val: f64, inc: f64) -> bool {
    if !val.is_finite() || !inc.is_finite() || inc <= 0.0 {
        return false;
    }
    let ratio = val / inc;
    (ratio - ratio.round()).abs() <= 1e-7
}

fn format_size_display_precise(val: f64, unit: &str, inc: f64, ccy: &str, lang: &str) -> String {
    let val_dec = increment_decimals(val.abs().max(1e-6)).min(4);
    let eff_inc = if (val - val.round()).abs() < 1e-6 && matches!(unit, "shares" | "lots") {
        inc.max(1.0)
    } else if val_dec > increment_decimals(inc) {
        10_f64.powi(-(val_dec as i32))
    } else {
        inc
    };
    format_size_display_lang(val, unit, eff_inc, ccy, lang)
}

pub fn format_size_display_lang(val: f64, unit: &str, inc: f64, ccy: &str, lang: &str) -> String {
    let dec = increment_decimals(inc).max(2);
    let share_dec = if (val - val.round()).abs() < 1e-6 && inc >= 1.0 - 1e-9 {
        0
    } else {
        increment_decimals(inc).max(2)
    };
    match unit {
        "pct_of_holding" => format!("{val:.dec$}%"),
        "weight_pp" => format!("{val:.dec$} pp"),
        "cash" => format_money(val, ccy),
        "shares" => {
            if lang == "ja" {
                format!("{val:.share_dec$}株")
            } else if share_dec == 0 && (val - 1.0).abs() < 1e-6 {
                "1 share".to_string()
            } else {
                format!("{val:.share_dec$} shares")
            }
        }
        "lots" => {
            if lang == "ja" {
                format!("{val:.share_dec$}単元")
            } else if share_dec == 0 && (val - 1.0).abs() < 1e-6 {
                "1 lot".to_string()
            } else {
                format!("{val:.share_dec$} lots")
            }
        }
        _ => format!("{val:.dec$}%"),
    }
}

fn format_continuous_size(val: f64, unit: &str, ccy: &str, lang: &str) -> String {
    match unit {
        "pct_of_holding" => format!("{val:.6}%"),
        "weight_pp" => format!("{val:.6} pp"),
        "cash" => {
            let sym = match ccy.trim().to_ascii_uppercase().as_str() {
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
            format!("{sym}{val:.6}")
        }
        "shares" => {
            if lang == "ja" {
                format!("{val:.4}株")
            } else {
                format!("{val:.4} shares")
            }
        }
        "lots" => {
            if lang == "ja" {
                format!("{val:.4}単元")
            } else {
                format!("{val:.4} lots")
            }
        }
        _ => format!("{val:.6}%"),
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

fn is_retirement_like(
    account_id: &str,
    label: Option<&str>,
    tax_wrapper: Option<&str>,
    liq: Option<LiquidityTier>,
) -> bool {
    if matches!(liq, Some(LiquidityTier::Retirement)) {
        return true;
    }
    let hay = format!(
        "{} {} {}",
        account_id.to_ascii_lowercase(),
        label.unwrap_or("").to_ascii_lowercase(),
        tax_wrapper.unwrap_or("").to_ascii_lowercase()
    );
    names_retirement_account(&hay) || hay.contains("dc_")
}

/// Whether lower-case text names a retirement account. "IRA" must be a word of its own:
/// it is also part of "Akira" and "aspirational".
pub(crate) fn names_retirement_account(lower: &str) -> bool {
    [
        "retirement",
        "401k",
        "pension",
        "ideco",
        "退職",
        "年金",
        "確定拠出",
    ]
    .iter()
    .any(|name| lower.contains(name))
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "ira" || word == "iras")
}

fn account_matches_filter(
    filter: &str,
    account_id: &str,
    label: Option<&str>,
    tax_wrapper: Option<&str>,
    liq: Option<LiquidityTier>,
) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() {
        return false;
    }
    if f == "retirement" || f == "pension" || f == "退職" {
        return is_retirement_like(account_id, label, tax_wrapper, liq);
    }
    account_id.eq_ignore_ascii_case(&f)
        || label.is_some_and(|l| l.eq_ignore_ascii_case(&f) || l.to_ascii_lowercase().contains(&f))
        || tax_wrapper.is_some_and(|w| w.to_ascii_lowercase().contains(&f))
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
    /// Effect per 1.0 unit of canonical `x` (% of original holding) in the REQUESTED direction.
    slope_pct_per_pct_holding: f64,
    slope_rep_per_pct_holding: f64,
    /// Best P&L among ALL rows of the agreed comparison universe, the compared example included.
    best_universe_pnl_pct: Option<f64>,
    best_universe_pnl_rep: Option<f64>,
    universe_complete: bool,
}

#[derive(Debug, Clone)]
struct ResolvedRuleTarget {
    rule: ComparisonThresholdRule,
    eff_threshold: f64,
    target_col_indices: Vec<usize>,
}

impl ResolvedRuleTarget {
    /// `(passes, margin, observed value)` in the rule's own unit at size `x_pct` (% of the
    /// original holding) in one market, with the fee deducted once, against `limit`.
    fn outcome(
        &self,
        ev: &MarketLinearEvidence,
        limit: f64,
        x_pct: f64,
        fee_reporting: f64,
        fee_pct_of_nav: f64,
    ) -> (bool, f64, f64) {
        let in_rule_unit = |rep: f64, pct: f64| match self.rule.unit.as_str() {
            "reporting_money" => rep,
            "pct_points" => pct * 100.0,
            _ => pct,
        };
        let change = in_rule_unit(
            clean_zero(ev.slope_rep_per_pct_holding * x_pct - fee_reporting),
            clean_zero(ev.slope_pct_per_pct_holding * x_pct - fee_pct_of_nav),
        );
        let base = in_rule_unit(ev.base_pnl_rep, ev.base_pnl_pct);
        let (margin, observed) = match self.rule.kind.as_str() {
            "min_savings" | "min_delta_vs_baseline" => (change - limit, change),
            "max_upside_cost" | "max_drag_vs_baseline" => {
                let cost = clean_zero((-change).max(0.0));
                (limit - cost, cost)
            }
            "max_regret" => {
                let best_universe = in_rule_unit(
                    ev.best_universe_pnl_rep.unwrap_or(ev.base_pnl_rep),
                    ev.best_universe_pnl_pct.unwrap_or(ev.base_pnl_pct),
                );
                let regret = clean_zero((best_universe - (base + change)).max(0.0));
                (limit - regret, regret)
            }
            "min_absolute_pnl" => (base + change - limit, base + change),
            _ => return (false, -1.0, 0.0),
        };
        let margin = clean_zero(margin);
        (margin >= -1e-9, margin, observed)
    }
}

#[derive(Debug, Clone)]
struct ResolvedAccount {
    account_id: String,
    account_label: String,
    /// Rows with the same key settle from the same cash balance.
    funding_key: String,
    tax_wrapper: Option<String>,
    instrument_id: Option<String>,
    total_shares: f64,
    locked_shares: f64,
    available_shares: f64,
    step_shares: f64,
    fee_fixed_reporting: f64,
    fee_bps: f64,
    fee_known: bool,
    unit_price_reporting: f64,
    cash_available_reporting: Option<f64>,
    locked_reason: Option<String>,
}

#[derive(Debug, Clone)]
struct AccountDpSolution {
    total_fee: f64,
    unknown_fee_used: bool,
    leg_units: Vec<usize>,
    tie_splits: Vec<Vec<usize>>,
}

#[derive(Debug, Clone)]
struct AccountDpTable {
    quantum: f64,
    bounded_incomplete: bool,
    work_budget_exceeded: bool,
    work_steps_evaluated: usize,
    table: Vec<Option<AccountDpSolution>>,
}

/// Combine every reachable split with every option of one more account, keeping the cheapest
/// split (known fees first) per share count. `None` when the work budget runs out.
fn extend_splits(
    base: &[Option<AccountDpSolution>],
    options: &[(usize, AccountDpSolution)],
    work_steps: &mut usize,
    affordable: impl Fn(usize, f64) -> bool,
) -> Option<Vec<Option<AccountDpSolution>>> {
    let mut next: Vec<Option<AccountDpSolution>> = vec![None; base.len()];
    for (k, cur) in base.iter().enumerate() {
        let Some(cur) = cur else {
            continue;
        };
        for (d, option) in options {
            let nk = k + d;
            if nk >= base.len() {
                break;
            }
            *work_steps += 1;
            if *work_steps > MAX_DP_TRANSITIONS {
                return None;
            }
            let cand_fee = cur.total_fee + option.total_fee;
            if *d > 0 && !affordable(nk, cand_fee) {
                continue;
            }
            let cand_unknown = cur.unknown_fee_used || option.unknown_fee_used;
            let cand_legs: Vec<usize> = cur
                .leg_units
                .iter()
                .zip(&option.leg_units)
                .map(|(a, b)| a + b)
                .collect();
            let Some(existing) = &mut next[nk] else {
                next[nk] = Some(AccountDpSolution {
                    total_fee: cand_fee,
                    unknown_fee_used: cand_unknown,
                    leg_units: cand_legs,
                    tie_splits: Vec::new(),
                });
                continue;
            };
            // Strictly prefer known-fee splits over unknown-fee splits so an account with an
            // omitted fee NEVER masquerades as $0 and wins over a known-fee split!
            if cand_unknown && !existing.unknown_fee_used {
                continue;
            }
            let better_known = !cand_unknown && existing.unknown_fee_used;
            if better_known || cand_fee < existing.total_fee - 1e-9 {
                existing.total_fee = cand_fee;
                existing.unknown_fee_used = cand_unknown;
                existing.leg_units = cand_legs;
                existing.tie_splits.clear();
            } else if (cand_fee - existing.total_fee).abs() <= 1e-9
                && cand_legs != existing.leg_units
            {
                let tied = if cand_legs < existing.leg_units {
                    std::mem::replace(&mut existing.leg_units, cand_legs)
                } else {
                    cand_legs
                };
                if existing.tie_splits.len() < 4 && !existing.tie_splits.contains(&tied) {
                    existing.tie_splits.push(tied);
                }
            }
        }
    }
    Some(next)
}

impl AccountDpTable {
    #[allow(clippy::too_many_arguments)]
    fn build(
        accounts: &[ResolvedAccount],
        quantum: f64,
        cap_units: Option<usize>,
        is_trim: bool,
        apply_fees: bool,
        enforce_known_fees: bool,
        opening_cash_rep: f64,
    ) -> Self {
        let n_acc = accounts.len();
        let units_of = |shares: f64| ((shares / quantum) + 1e-9).floor().max(0.0) as usize;
        let nothing_traded = || AccountDpSolution {
            total_fee: 0.0,
            unknown_fee_used: false,
            leg_units: vec![0; n_acc],
            tie_splits: Vec::new(),
        };

        // Rows that settle from one cash balance are split among themselves first, so that the
        // balance is spent once.
        let mut funding: IndexMap<&str, Vec<usize>> = IndexMap::new();
        for (ai, a) in accounts.iter().enumerate() {
            funding.entry(&a.funding_key).or_default().push(ai);
        }
        let mut raw_max_units: usize = 0;
        let mut acc_bounds: Vec<(usize, usize)> = vec![(1, 0); n_acc];
        for rows in funding.values() {
            let mut group_units = 0_usize;
            let mut cash_units = usize::MAX;
            for &ai in rows {
                let a = &accounts[ai];
                let step_u = ((a.step_shares / quantum).round() as usize).max(1);
                let avail_u = if is_trim {
                    units_of(a.available_shares)
                } else if a.available_shares > 0.0
                    || (a.total_shares == 0.0 && a.locked_reason.is_none())
                {
                    if let Some(acct_cash) = a.cash_available_reporting {
                        cash_units = cash_units.min(if a.unit_price_reporting > 0.0 {
                            units_of(acct_cash / a.unit_price_reporting)
                        } else {
                            0
                        });
                    }
                    cap_units.unwrap_or(0).min(cash_units)
                } else {
                    0
                };
                let usable_u = (avail_u / step_u) * step_u;
                group_units = group_units.saturating_add(usable_u);
                acc_bounds[ai] = (step_u, usable_u);
            }
            raw_max_units = raw_max_units.saturating_add(group_units.min(cash_units));
        }
        let target_max = cap_units
            .map(|c| raw_max_units.min(c))
            .unwrap_or(raw_max_units);
        let mut bounded_incomplete = target_max > MAX_DP_STATES;
        let max_units = target_max.min(MAX_DP_STATES);

        let mut dp: Vec<Option<AccountDpSolution>> = vec![None; max_units + 1];
        dp[0] = Some(nothing_traded());

        let mut work_steps_evaluated: usize = 0;
        let mut work_budget_exceeded = false;

        for rows in funding.values() {
            let account_cash = rows
                .iter()
                .filter_map(|&ai| accounts[ai].cash_available_reporting)
                .reduce(f64::min)
                .filter(|_| !is_trim);
            let price = accounts[rows[0]].unit_price_reporting;
            let gross = |units: usize| (units as f64) * quantum * price;
            let within_account_cash = |units: usize, fee: f64| {
                units == 0 || account_cash.is_none_or(|cash| gross(units) + fee <= cash + 1e-6)
            };
            let within_opening_cash = |units: usize, fee: f64| {
                is_trim || units == 0 || gross(units) + fee <= opening_cash_rep + 1e-6
            };

            let mut group_options: Option<Vec<(usize, AccountDpSolution)>> = None;
            for &ai in rows {
                let acc = &accounts[ai];
                let (step_u, usable_u) = acc_bounds[ai];
                if usable_u == 0 {
                    continue;
                }
                let row_options = (0..=usable_u.min(max_units)).step_by(step_u).map(|d| {
                    let mut option = nothing_traded();
                    option.leg_units[ai] = d;
                    if d > 0 {
                        if apply_fees {
                            option.total_fee = acc.fee_fixed_reporting
                                + (d as f64)
                                    * quantum
                                    * acc.unit_price_reporting
                                    * (acc.fee_bps / 10_000.0);
                        }
                        option.unknown_fee_used = enforce_known_fees && !acc.fee_known;
                    }
                    (d, option)
                });
                let options: Vec<_> = match group_options.take() {
                    None => row_options.collect(),
                    Some(so_far) => {
                        let mut table = vec![None; max_units + 1];
                        for (units, option) in so_far {
                            table[units] = Some(option);
                        }
                        let row_options: Vec<_> = row_options.collect();
                        let Some(table) = extend_splits(
                            &table,
                            &row_options,
                            &mut work_steps_evaluated,
                            |_, _| true,
                        ) else {
                            work_budget_exceeded = true;
                            break;
                        };
                        table
                            .into_iter()
                            .enumerate()
                            .filter_map(|(units, slot)| Some((units, slot?)))
                            .collect()
                    }
                };
                group_options = Some(
                    options
                        .into_iter()
                        .filter(|(units, option)| within_account_cash(*units, option.total_fee))
                        .collect(),
                );
            }
            let next = match group_options {
                _ if work_budget_exceeded => None,
                None => continue,
                Some(options) => extend_splits(
                    &dp,
                    &options,
                    &mut work_steps_evaluated,
                    within_opening_cash,
                ),
            };
            let Some(next) = next else {
                work_budget_exceeded = true;
                bounded_incomplete = true;
                break;
            };
            dp = next;
        }

        Self {
            quantum,
            bounded_incomplete,
            work_budget_exceeded,
            work_steps_evaluated,
            table: dp,
        }
    }

    fn lookup_shares(&self, shares: f64) -> Option<&AccountDpSolution> {
        if !shares.is_finite() || shares < -1e-9 {
            return None;
        }
        let ratio = shares / self.quantum;
        let rounded = ratio.round();
        if (ratio - rounded).abs() > 1e-6 || rounded < 0.0 {
            return None;
        }
        let idx = rounded as usize;
        self.table.get(idx).and_then(|o| o.as_ref())
    }

    fn nearest_reachable_shares(&self, shares: f64) -> Vec<f64> {
        let mut below: Option<f64> = None;
        let mut above: Option<f64> = None;
        for (k, slot) in self.table.iter().enumerate() {
            if slot.is_some() {
                let s = (k as f64) * self.quantum;
                if s < shares - 1e-9 {
                    below = Some(s);
                } else if s > shares + 1e-9 && above.is_none() {
                    above = Some(s);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(b) = below {
            out.push(b);
        }
        if let Some(a) = above {
            out.push(a);
        }
        out
    }
}

/// Largest share amount that every value is a whole multiple of.
fn detect_exact_quantum(values: &[f64]) -> std::result::Result<f64, String> {
    /// Finest supported precision: 0.0001 shares.
    const UNITS_PER_SHARE: f64 = 10_000.0;
    let mut common = 0_u64;
    for v in values.iter().filter(|v| v.is_finite() && **v > 0.0) {
        let units = v * UNITS_PER_SHARE;
        if units < 0.5 || (units - units.round()).abs() > 1e-4 {
            return Err(
                "Unsupported fractional share/lot step precision (steps must align to exact multiples of at least 0.0001 shares)."
                    .to_string(),
            );
        }
        common = gcd_u64(common, units.round() as u64);
    }
    Ok(if common == 0 {
        1.0
    } else {
        common as f64 / UNITS_PER_SHARE
    })
}

/// Smallest share amount that is a whole number of both steps.
pub fn intersect_step_and_lot(step: f64, lot_size: f64) -> std::result::Result<f64, String> {
    let q = detect_exact_quantum(&[step, lot_size])?;
    let step_u = (step / q).round() as u64;
    let lot_u = (lot_size / q).round() as u64;
    if step_u == 0 || lot_u == 0 {
        return Err("Invalid zero step or lot size.".to_string());
    }
    let lcm_u = checked_lcm_u64(step_u, lot_u).ok_or_else(|| {
        "Account step and lot size intersection overflows safe bounds.".to_string()
    })?;
    Ok(clean_zero(((lcm_u as f64) * q * 1e10).round() / 1e10))
}

/// Group sorted discrete feasible values into contiguous intervals (exposing disconnected gaps!).
fn group_disconnected_intervals(
    feasible_sizes: &[f64],
    step: f64,
    unit: &str,
    ccy: &str,
    lang: &str,
) -> Vec<SizingInterval> {
    if feasible_sizes.is_empty() {
        return Vec::new();
    }
    let mut runs: Vec<SizingInterval> = Vec::new();
    let mut start = feasible_sizes[0];
    let mut prev = feasible_sizes[0];
    let mut count = 1_usize;

    for &v in feasible_sizes.iter().skip(1) {
        if (v - prev - step).abs() <= step * 1e-4 + 1e-7 {
            prev = v;
            count += 1;
        } else {
            let lbl = if (start - prev).abs() < 1e-9 {
                format_size_display_lang(start, unit, step, ccy, lang)
            } else {
                format!(
                    "{}–{}",
                    format_size_display_lang(start, unit, step, ccy, lang),
                    format_size_display_lang(prev, unit, step, ccy, lang)
                )
            };
            runs.push(SizingInterval {
                continuous_min: start,
                continuous_max: prev,
                discrete_min: Some(start),
                discrete_max: Some(prev),
                discrete_count: Some(count),
                label: Some(lbl),
            });
            start = v;
            prev = v;
            count = 1;
        }
    }
    let lbl = if (start - prev).abs() < 1e-9 {
        format_size_display_lang(start, unit, step, ccy, lang)
    } else {
        format!(
            "{}–{}",
            format_size_display_lang(start, unit, step, ccy, lang),
            format_size_display_lang(prev, unit, step, ccy, lang)
        )
    };
    runs.push(SizingInterval {
        continuous_min: start,
        continuous_max: prev,
        discrete_min: Some(start),
        discrete_max: Some(prev),
        discrete_count: Some(count),
        label: Some(lbl),
    });
    runs
}

struct ResolvedAccountsBundle {
    accounts: Vec<ResolvedAccount>,
    any_fee_known: bool,
    all_usable_fees_known: bool,
    missing_fee_account_labels: Vec<String>,
    mark_price: Option<f64>,
}

type QuantityAccountsResult =
    std::result::Result<ResolvedAccountsBundle, (String, Vec<String>, &'static str, &'static str)>;

/// Resolve per-account share inventory, locks, lot sizes (exact LCM intersection), unit marks
/// (including `payload["valuation_positions"]`), mark consistency, sleeve reconciliation, and fees.
#[allow(clippy::too_many_arguments)]
fn resolve_quantity_accounts(
    base_sample: &AnalysisRunRecord,
    ticker: &str,
    proceeds_ticker: &str,
    req: &PositionSizingRequest,
    unit: &str,
    inc: f64,
    sleeve_value_ccy: Option<f64>,
    is_trim: bool,
    ccy: &str,
    lang: &str,
) -> QuantityAccountsResult {
    let apply_global_lot =
        unit == "lots" || (req.lot_size.is_some() && req.compare_sizes.is_empty());
    if let Some(raw_ls) = req.lot_size {
        if !raw_ls.is_finite() || raw_ls <= 0.0 {
            return Err((
                format!("Invalid lot size ({raw_ls}): lot size must be strictly positive."),
                vec!["Strictly positive exchange lot size".to_string()],
                "unsupported",
                "complete",
            ));
        }
    }
    let global_lot = req.lot_size.filter(|v| v.is_finite() && *v > 0.0);

    let mut out = Vec::new();

    // 1. Explicit per-account constraints take precedence when supplied
    if !req.account_constraints.is_empty() {
        for ac in &req.account_constraints {
            if ac.total_shares < 0.0 || !ac.total_shares.is_finite() {
                return Err((
                    format!("Account '{}' has invalid share quantity.", ac.account_id),
                    vec![format!("Valid share quantity for {}", ac.account_id)],
                    "unsupported",
                    "complete",
                ));
            }
            if !ac.locked_shares.is_finite()
                || ac.locked_shares < -1e-9
                || ac.locked_shares > ac.total_shares + 1e-9
            {
                return Err((
                    format!(
                        "Account '{}' has invalid locked_shares ({}) for total_shares ({}).",
                        ac.account_id, ac.locked_shares, ac.total_shares
                    ),
                    vec![format!(
                        "Valid locked_shares in [0, total_shares] for {}",
                        ac.account_id
                    )],
                    "unsupported",
                    "complete",
                ));
            }
            if let Some(st) = ac.step_shares {
                if !st.is_finite() || st <= 0.0 {
                    return Err((
                        format!(
                            "Account '{}' has invalid step_shares ({st}): must be strictly positive.",
                            ac.account_id
                        ),
                        vec![format!("Positive step_shares for {}", ac.account_id)],
                        "unsupported",
                        "complete",
                    ));
                }
            }
            if let Some(ff) = ac.fee_fixed_reporting {
                if !ff.is_finite() || ff < -1e-9 {
                    return Err((
                        format!(
                            "Account '{}' has invalid fixed fee ({ff}): must be non-negative.",
                            ac.account_id
                        ),
                        vec![format!("Non-negative fee for {}", ac.account_id)],
                        "unsupported",
                        "complete",
                    ));
                }
            }
            if let Some(fb) = ac.fee_bps {
                if !fb.is_finite() || fb < -1e-9 {
                    return Err((
                        format!(
                            "Account '{}' has invalid fee_bps ({fb}): must be non-negative.",
                            ac.account_id
                        ),
                        vec![format!("Non-negative fee_bps for {}", ac.account_id)],
                        "unsupported",
                        "complete",
                    ));
                }
            }
            if let Some(ca) = ac.cash_available_reporting {
                if !ca.is_finite() || ca < -1e-9 {
                    return Err((
                        format!(
                            "Account '{}' has invalid cash_available_reporting ({ca}).",
                            ac.account_id
                        ),
                        vec![format!("Non-negative cash balance for {}", ac.account_id)],
                        "unsupported",
                        "complete",
                    ));
                }
            }

            let up_res: std::result::Result<Option<f64>, String> =
                if let Some(raw_p) = ac.unit_price_reporting {
                    if !raw_p.is_finite() || raw_p <= 0.0 {
                        Err(format!(
                            "Account '{}' has invalid unit_price_reporting ({raw_p}).",
                            ac.account_id
                        ))
                    } else if let Some(ref p_ccy) = ac.unit_price_currency {
                        Ok(convert_amount_via_run_fx(base_sample, raw_p, p_ccy, ccy))
                    } else {
                        Ok(Some(raw_p))
                    }
                } else if let Some(p) = base_sample.resolved_positions.iter().find(|p| {
                    p.ticker.eq_ignore_ascii_case(ticker)
                        && p.account
                            .as_deref()
                            .map(|a| a.eq_ignore_ascii_case(&ac.account_id))
                            .unwrap_or(false)
                }) {
                    position_mark_in_ccy(base_sample, p, ccy)
                } else if let Some(p) = base_sample
                    .resolved_positions
                    .iter()
                    .find(|p| p.ticker.eq_ignore_ascii_case(ticker))
                {
                    position_mark_in_ccy(base_sample, p, ccy)
                } else {
                    Ok(None)
                };

            let price = match up_res {
                Ok(Some(pr)) if pr.is_finite() && pr > 0.0 => pr,
                Err(msg) => {
                    return Err((
                        msg,
                        vec![format!(
                            "Consistent unit mark price for {ticker} ({})",
                            ac.account_id
                        )],
                        "missing_data",
                        "mark_mismatch",
                    ));
                }
                _ => {
                    return Err((
                        if lang == "ja" {
                            format!(
                                "口座「{}」の `{ticker}` 評価単価（マーク価格）が欠落しているため株数サイズを確定できません。",
                                ac.account_id
                            )
                        } else {
                            format!(
                                "Missing pinned unit mark price for `{ticker}` in account '{}'; cannot compute exact share/cash sizing.",
                                ac.account_id
                            )
                        },
                        vec![format!(
                            "Pinned unit mark price for {ticker} ({})",
                            ac.account_id
                        )],
                        "missing_data",
                        "missing_marks",
                    ));
                }
            };

            let user_locked = req.locked_accounts.iter().any(|f| {
                account_matches_filter(
                    f,
                    &ac.account_id,
                    ac.account_label.as_deref(),
                    ac.tax_wrapper.as_deref(),
                    None,
                )
            });
            let user_excluded = ac.excluded
                || req.excluded_accounts.iter().any(|f| {
                    account_matches_filter(
                        f,
                        &ac.account_id,
                        ac.account_label.as_deref(),
                        ac.tax_wrapper.as_deref(),
                        None,
                    )
                });
            let is_locked = ac.locked || user_locked || user_excluded;
            let eff_locked = if is_locked {
                ac.total_shares
            } else {
                ac.locked_shares.clamp(0.0, ac.total_shares)
            };
            let avail = (ac.total_shares - eff_locked).max(0.0);
            let mut step = ac.step_shares.unwrap_or_else(|| {
                if ac.allow_fractional && inc > 0.0 && inc < 1.0 && unit == "shares" {
                    inc
                } else {
                    1.0
                }
            });
            if apply_global_lot {
                if let Some(ls) = global_lot {
                    step = match intersect_step_and_lot(step, ls) {
                        Ok(v) => v,
                        Err(e) => {
                            return Err((
                                e,
                                vec!["Compatible account step and exchange lot size".to_string()],
                                "unsupported",
                                "complete",
                            ));
                        }
                    };
                }
            }
            let fee_known = ac.fee_fixed_reporting.is_some() || ac.fee_bps.is_some();
            let fee_fixed_ccy = match ac.fee_fixed_reporting {
                Some(ff) => {
                    let f_ccy = ac.fee_currency.as_deref().unwrap_or(ccy);
                    match convert_amount_via_run_fx(base_sample, ff.max(0.0), f_ccy, ccy) {
                        Some(v) => v,
                        None => {
                            return Err((
                                format!("Pinned FX conversion from {f_ccy} to {ccy} unavailable for account '{}' fee.", ac.account_id),
                                vec![format!("Pinned FX rate {f_ccy}/{ccy}")],
                                "missing_data",
                                "missing_fees",
                            ));
                        }
                    }
                }
                None => 0.0,
            };
            let locked_reason = if user_excluded {
                Some("Excluded from scope".to_string())
            } else if user_locked {
                Some("Locked by user instruction".to_string())
            } else if ac.locked {
                Some("Account locked".to_string())
            } else if eff_locked > 0.0 {
                Some(format!("{eff_locked:.0} shares locked"))
            } else {
                None
            };
            out.push(ResolvedAccount {
                funding_key: ac.account_id.to_ascii_lowercase(),
                account_id: ac.account_id.clone(),
                account_label: ac
                    .account_label
                    .clone()
                    .unwrap_or_else(|| ac.account_id.clone()),
                tax_wrapper: ac.tax_wrapper.clone(),
                instrument_id: ac.instrument_id.clone(),
                total_shares: ac.total_shares,
                locked_shares: eff_locked,
                available_shares: avail,
                step_shares: step,
                fee_fixed_reporting: fee_fixed_ccy,
                fee_bps: ac.fee_bps.unwrap_or(0.0).max(0.0),
                fee_known,
                unit_price_reporting: price,
                cash_available_reporting: ac.cash_available_reporting,
                locked_reason,
            });
        }
    } else {
        // 2. Otherwise inspect `base_sample.resolved_positions` for non-weight quantity records
        let matching_positions: Vec<_> = base_sample
            .resolved_positions
            .iter()
            .filter(|p| {
                p.ticker.eq_ignore_ascii_case(ticker)
                    && !matches!(p.input_mode, PositionInputMode::Weight)
                    && p.quantity > 0.0
            })
            .collect();

        if matching_positions.is_empty() {
            return Ok(ResolvedAccountsBundle {
                accounts: Vec::new(),
                any_fee_known: false,
                all_usable_fees_known: false,
                missing_fee_account_labels: Vec::new(),
                mark_price: None,
            });
        }

        for (idx, p) in matching_positions.iter().enumerate() {
            let price = match position_mark_in_ccy(base_sample, p, ccy) {
                Ok(Some(pr)) if pr.is_finite() && pr > 0.0 => pr,
                Err(msg) => {
                    return Err((
                        msg,
                        vec![format!(
                            "Unambiguous pinned unit mark price for {ticker} ({})",
                            p.position_id
                        )],
                        "missing_data",
                        "mark_mismatch",
                    ));
                }
                _ => {
                    return Err((
                        if lang == "ja" {
                            format!(
                                "`{ticker}`（口座: {}）の評価単価（マーク価格）が欠落しているため、株数サイズを算出できません。",
                                p.account.as_deref().unwrap_or(&p.position_id)
                            )
                        } else {
                            format!(
                                "Missing pinned mark price for `{ticker}` (position `{}`); Nami will not fabricate unit prices.",
                                p.position_id
                            )
                        },
                        vec![format!(
                            "Pinned unit mark price for {ticker} ({})",
                            p.position_id
                        )],
                        "missing_data",
                        "missing_marks",
                    ));
                }
            };

            let acct_id = p
                .account
                .clone()
                .unwrap_or_else(|| format!("acct_{}", idx + 1));
            let acct_label = p
                .account
                .clone()
                .or_else(|| p.brokerage.clone())
                .unwrap_or_else(|| format!("Account {}", idx + 1));
            let liq = Some(p.effective_liquidity());
            let user_locked = req.locked_accounts.iter().any(|f| {
                account_matches_filter(
                    f,
                    &acct_id,
                    Some(&acct_label),
                    p.tax_wrapper.as_deref(),
                    liq,
                )
            });
            let user_excluded = req.excluded_accounts.iter().any(|f| {
                account_matches_filter(
                    f,
                    &acct_id,
                    Some(&acct_label),
                    p.tax_wrapper.as_deref(),
                    liq,
                )
            });
            let note_locked_shares = parse_note_f64(&p.notes, "locked_shares=").unwrap_or(0.0);
            let note_step = parse_note_f64(&p.notes, "step_shares=");
            let note_fee_fixed = parse_note_f64(&p.notes, "fee_fixed=");
            let note_fee_bps = parse_note_f64(&p.notes, "fee_bps=");
            let note_cash_avail = parse_note_f64(&p.notes, "cash_available=");
            let fee_known = note_fee_fixed.is_some() || note_fee_bps.is_some();

            let fee_fixed_ccy = match note_fee_fixed {
                Some(ff) => {
                    if ff < -1e-9 {
                        return Err((
                            format!("Position '{}' has negative fee_fixed={ff}.", p.position_id),
                            vec!["Non-negative fixed fee".to_string()],
                            "unsupported",
                            "complete",
                        ));
                    }
                    match convert_amount_via_run_fx(
                        base_sample,
                        ff.max(0.0),
                        &base_sample.reporting_currency,
                        ccy,
                    ) {
                        Some(v) => v,
                        None => {
                            return Err((
                                format!(
                                    "Pinned FX conversion from {} to {ccy} unavailable for position '{}' fixed fee.",
                                    base_sample.reporting_currency, p.position_id
                                ),
                                vec![format!(
                                    "Pinned FX rate {}/{ccy}",
                                    base_sample.reporting_currency
                                )],
                                "missing_data",
                                "missing_fees",
                            ));
                        }
                    }
                }
                None => 0.0,
            };
            let cash_avail_ccy = if let Some(ca) = note_cash_avail {
                match convert_amount_via_run_fx(
                    base_sample,
                    ca.max(0.0),
                    &base_sample.reporting_currency,
                    ccy,
                ) {
                    Some(v) => Some(v),
                    None => {
                        return Err((
                            format!(
                                "Pinned FX conversion from {} to {ccy} unavailable for account '{}' cash balance.",
                                base_sample.reporting_currency, acct_label
                            ),
                            vec![format!(
                                "Pinned FX rate {}/{ccy}",
                                base_sample.reporting_currency
                            )],
                            "missing_data",
                            "missing_fx",
                        ));
                    }
                }
            } else {
                // Only the proceeds currency can pay for the order; other balances just show
                // that this account's cash is tracked.
                let mut sum = 0.0_f64;
                let mut tracks_cash = false;
                let mut proceeds_rows_in_acct = 0usize;
                for cp in &base_sample.resolved_positions {
                    let acct_hit = cp.account.as_deref().is_some_and(|a| {
                        a.eq_ignore_ascii_case(&acct_id) || a.eq_ignore_ascii_case(&acct_label)
                    }) || (cp.account.is_none()
                        && cp.brokerage.as_deref().is_some_and(|b| {
                            b.eq_ignore_ascii_case(&acct_id) || b.eq_ignore_ascii_case(&acct_label)
                        }));
                    if !acct_hit {
                        continue;
                    }
                    tracks_cash |= cp.asset_class.is_cash_like() || is_cash_ticker(&cp.ticker);
                    if cp.ticker.eq_ignore_ascii_case(proceeds_ticker) {
                        proceeds_rows_in_acct += 1;
                        tracks_cash = true;
                        let raw_val = cp
                            .manual_market_value
                            .unwrap_or(cp.quantity * cp.unit_multiplier.max(1e-12))
                            .max(0.0);
                        match convert_amount_via_run_fx(base_sample, raw_val, &cp.currency, ccy) {
                            Some(cv) => sum += cv,
                            None => {
                                return Err((
                                    format!(
                                        "Pinned FX conversion from {} to {ccy} unavailable for cash position '{}' in account '{}'.",
                                        cp.currency, cp.position_id, acct_label
                                    ),
                                    vec![format!("Pinned FX rate {}/{ccy}", cp.currency)],
                                    "missing_data",
                                    "missing_fx",
                                ));
                            }
                        }
                    }
                }
                if proceeds_rows_in_acct > 1 {
                    return Err((
                        if lang == "ja" {
                            format!(
                                "口座「{acct_label}」に `{proceeds_ticker}` のキャッシュ明細が {proceeds_rows_in_acct} 件重複しているため、決済先を推測せずプレビューをブロックしました。"
                            )
                        } else {
                            format!(
                                "Ambiguous duplicate `{proceeds_ticker}` cash rows ({proceeds_rows_in_acct} rows) in account '{acct_label}'; refusing to guess which cash balance to settle."
                            )
                        },
                        vec![format!(
                            "Single unique `{proceeds_ticker}` cash row per account ({acct_label})"
                        )],
                        "missing_data",
                        "ambiguous_cash_rows",
                    ));
                }
                tracks_cash.then_some(sum)
            };

            let eff_locked = if user_locked || user_excluded {
                p.quantity
            } else {
                note_locked_shares.clamp(0.0, p.quantity)
            };
            let avail = (p.quantity - eff_locked).max(0.0);
            let mut step = note_step.filter(|v| *v > 0.0).unwrap_or_else(|| {
                if unit == "shares" && inc > 0.0 && inc < 1.0 && p.notes.contains("fractional=true")
                {
                    inc
                } else {
                    1.0
                }
            });
            if apply_global_lot {
                if let Some(ls) = global_lot {
                    step = match intersect_step_and_lot(step, ls) {
                        Ok(v) => v,
                        Err(e) => {
                            return Err((
                                e,
                                vec!["Compatible account step and exchange lot size".to_string()],
                                "unsupported",
                                "complete",
                            ));
                        }
                    };
                }
            }
            let locked_reason = if user_excluded {
                Some("Excluded from scope".to_string())
            } else if user_locked {
                Some(
                    if is_retirement_like(
                        &acct_id,
                        Some(&acct_label),
                        p.tax_wrapper.as_deref(),
                        liq,
                    ) {
                        "Locked by user instruction (retirement account)".to_string()
                    } else {
                        "Locked by user instruction".to_string()
                    },
                )
            } else if eff_locked > 0.0 {
                Some(format!("{eff_locked:.0} shares locked"))
            } else {
                None
            };

            out.push(ResolvedAccount {
                funding_key: acct_label.to_ascii_lowercase(),
                account_id: acct_id,
                account_label: acct_label,
                tax_wrapper: p.tax_wrapper.clone(),
                instrument_id: p.instrument_id.clone(),
                total_shares: p.quantity,
                locked_shares: eff_locked,
                available_shares: avail,
                step_shares: step,
                fee_fixed_reporting: fee_fixed_ccy,
                fee_bps: note_fee_bps.unwrap_or(0.0).max(0.0),
                fee_known,
                unit_price_reporting: price,
                cash_available_reporting: cash_avail_ccy,
                locked_reason,
            });
        }
    }

    // 3. Reconcile unit marks across accounts AND total position value against pinned portfolio sleeve!
    let mut ref_mark: Option<(String, f64)> = None;
    let mut total_marked_value = 0.0_f64;
    for a in &out {
        if a.total_shares > 1e-9 || a.available_shares > 1e-9 {
            if let Some((ref first_lbl, first_p)) = ref_mark {
                if (a.unit_price_reporting - first_p).abs() > (first_p * 1e-4).max(1e-4) {
                    return Err((
                        if lang == "ja" {
                            format!(
                                "`{ticker}` の口座間で評価単価（マーク価格）が不一致です（{}: {} vs {}: {}）。口座明細とポートフォリオ提示額が整合しないためプレビューをブロックしました。",
                                first_lbl,
                                format_money(first_p, ccy),
                                a.account_label,
                                format_money(a.unit_price_reporting, ccy)
                            )
                        } else {
                            format!(
                                "Inconsistent unit mark prices for `{ticker}` across accounts ({}: {} vs {}: {}); per-account leg gross would not reconcile with the portfolio offer.",
                                first_lbl,
                                format_money(first_p, ccy),
                                a.account_label,
                                format_money(a.unit_price_reporting, ccy)
                            )
                        },
                        vec![format!(
                            "Consistent dated mark price for {ticker} across all accounts"
                        )],
                        "missing_data",
                        "mark_mismatch",
                    ));
                }
            } else {
                ref_mark = Some((a.account_label.clone(), a.unit_price_reporting));
            }
            total_marked_value += a.total_shares * a.unit_price_reporting;
        }
    }
    if let Some(sleeve_val) = sleeve_value_ccy.filter(|v| v.is_finite() && *v > 0.0) {
        if total_marked_value > 0.0 {
            // Strict reconciliation tolerance (1 bp or 1 display cent): never let a loose
            // tolerance (such as 0.5% / S$120 on a S$30,000 sleeve) authorize a confirmable
            // plan whose per-account leg gross disagrees with the portfolio summary transfer.
            let tol = (sleeve_val * 1e-4).max(0.01);
            if (total_marked_value - sleeve_val).abs() > tol {
                return Err((
                    if lang == "ja" {
                        format!(
                            "`{ticker}` の口座評価額合計（{}）がポートフォリオ構成額（{}）と一致しないためプレビューをブロックしました（マーク価格・株数・為替の整合を確認してください）。",
                            format_money(total_marked_value, ccy),
                            format_money(sleeve_val, ccy)
                        )
                    } else {
                        format!(
                            "Mark/value mismatch for `{ticker}`: account legs sum to {} vs portfolio sleeve value {} (reconcile quantity × mark × multiplier × pinned FX before confirming).",
                            format_money(total_marked_value, ccy),
                            format_money(sleeve_val, ccy)
                        )
                    },
                    vec![format!(
                        "Reconciled quantity × mark × FX matching portfolio sleeve for {ticker}"
                    )],
                    "missing_data",
                    "mark_mismatch",
                ));
            }
        }
    }

    // Check duplicate same-account proceeds cash rows even when explicit account_constraints were supplied.
    for a in &out {
        let dup_count = base_sample
            .resolved_positions
            .iter()
            .filter(|cp| {
                cp.ticker.eq_ignore_ascii_case(proceeds_ticker)
                    && (cp.account.as_deref().is_some_and(|ac| {
                        ac.eq_ignore_ascii_case(&a.account_id)
                            || ac.eq_ignore_ascii_case(&a.account_label)
                    }) || (cp.account.is_none()
                        && cp.brokerage.as_deref().is_some_and(|b| {
                            b.eq_ignore_ascii_case(&a.account_id)
                                || b.eq_ignore_ascii_case(&a.account_label)
                        })))
            })
            .count();
        if dup_count > 1 {
            return Err((
                format!(
                    "Ambiguous duplicate `{proceeds_ticker}` cash rows ({dup_count} rows) in account '{}'; refusing to guess which cash balance to settle.",
                    a.account_label
                ),
                vec![format!(
                    "Single unique `{proceeds_ticker}` cash row per account ({})",
                    a.account_label
                )],
                "missing_data",
                "ambiguous_cash_rows",
            ));
        }
    }

    let mut out = match merge_lots_of_one_account(out) {
        Ok(v) => v,
        Err(e) => {
            return Err((
                e,
                vec!["Compatible lot steps within one account".to_string()],
                "unsupported",
                "complete",
            ));
        }
    };

    // Canonical account ordering guarantees 100% permutation invariance regardless of parent row order.
    out.sort_by_cached_key(|a| {
        let lower = |v: Option<&str>| v.unwrap_or("").to_ascii_lowercase();
        (
            a.account_id.to_ascii_lowercase(),
            lower(a.instrument_id.as_deref()),
            a.account_label.to_ascii_lowercase(),
            lower(a.tax_wrapper.as_deref()),
        )
    });

    if !is_trim && out.len() == 1 && out[0].cash_available_reporting.is_none() {
        let other_account_holds_cash = base_sample.resolved_positions.iter().any(|cp| {
            (cp.asset_class.is_cash_like() || is_cash_ticker(&cp.ticker))
                && cp.account.as_deref().is_some_and(|ac| {
                    !ac.eq_ignore_ascii_case(&out[0].account_id)
                        && !ac.eq_ignore_ascii_case(&out[0].account_label)
                })
        });
        if other_account_holds_cash {
            out[0].cash_available_reporting = Some(0.0);
        }
    }

    if !is_trim && out.len() > 1 {
        let usable_accts: Vec<&ResolvedAccount> = out
            .iter()
            .filter(|a| {
                a.available_shares > 1e-9 || (a.total_shares == 0.0 && a.locked_reason.is_none())
            })
            .collect();
        if !usable_accts.is_empty()
            && usable_accts
                .iter()
                .all(|a| a.cash_available_reporting.is_none())
        {
            return Err((
                if lang == "ja" {
                    "複数口座での買い増し（add）には口座別の利用可能キャッシュ残高が必要です。口座間の資金振替は仮定しません。".to_string()
                } else {
                    "Adding shares across multiple accounts requires per-account available cash balances; Nami never assumes cross-account funding.".to_string()
                },
                vec!["Per-account cash_available_reporting for each funding account".to_string()],
                "missing_data",
                "missing_account_cash",
            ));
        }
        // Any individual account without an explicit cash balance on multi-account `add` gets 0.0
        // rather than silently spending cash attributed to another account.
        for a in &mut out {
            if a.cash_available_reporting.is_none() {
                a.cash_available_reporting = Some(0.0);
            }
        }
    }

    let any_fee_known = out.iter().any(|a| a.fee_known);
    let mut missing_fee_account_labels = Vec::new();
    for a in &out {
        let usable = if is_trim {
            a.available_shares > 1e-9
        } else {
            a.available_shares > 1e-9 || (a.total_shares == 0.0 && a.locked_reason.is_none())
        };
        if usable && !a.fee_known {
            missing_fee_account_labels.push(a.account_label.clone());
        }
    }
    let all_usable_fees_known = missing_fee_account_labels.is_empty() && !out.is_empty();

    Ok(ResolvedAccountsBundle {
        accounts: out,
        any_fee_known,
        all_usable_fees_known,
        missing_fee_account_labels,
        mark_price: ref_mark.map(|(_, p)| p),
    })
}

/// Several lots of the ticker in one account and tax wrapper trade as one order: one step, one
/// fee and one cash balance. Terms recorded on any lot hold for the order; when lots disagree,
/// the costlier fee and the smaller balance win.
fn merge_lots_of_one_account(
    rows: Vec<ResolvedAccount>,
) -> std::result::Result<Vec<ResolvedAccount>, String> {
    let mut merged: Vec<ResolvedAccount> = Vec::with_capacity(rows.len());
    for row in rows {
        let wrapper = |a: &ResolvedAccount| a.tax_wrapper.as_deref().map(str::to_ascii_lowercase);
        let Some(acc) = merged
            .iter_mut()
            .find(|a| a.funding_key == row.funding_key && wrapper(a) == wrapper(&row))
        else {
            merged.push(row);
            continue;
        };
        acc.total_shares += row.total_shares;
        acc.locked_shares += row.locked_shares;
        acc.available_shares += row.available_shares;
        acc.step_shares = intersect_step_and_lot(acc.step_shares, row.step_shares)?;
        acc.fee_fixed_reporting = acc.fee_fixed_reporting.max(row.fee_fixed_reporting);
        acc.fee_bps = acc.fee_bps.max(row.fee_bps);
        acc.fee_known |= row.fee_known;
        acc.cash_available_reporting =
            match (acc.cash_available_reporting, row.cash_available_reporting) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        if acc.instrument_id != row.instrument_id {
            acc.instrument_id = match (acc.instrument_id.take(), row.instrument_id) {
                (Some(_), Some(_)) => None,
                (a, b) => a.or(b),
            };
        }
        acc.locked_reason = if acc.locked_shares > 0.0 && acc.available_shares > 0.0 {
            Some(format!("{:.0} shares locked", acc.locked_shares))
        } else {
            acc.locked_reason.take().or(row.locked_reason)
        };
    }
    Ok(merged)
}

fn parse_note_f64(notes: &str, prefix: &str) -> Option<f64> {
    let pos = notes.find(prefix)?;
    let tail = &notes[pos + prefix.len()..];
    let tok: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    tok.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn extract_valued_position_unit_mark_in_run_ccy(
    vp: &serde_json::Value,
    fallback_qty: f64,
    fallback_mult: f64,
) -> std::result::Result<Option<f64>, String> {
    let qty = vp
        .get("quantity")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(fallback_qty);
    let mult = vp
        .get("unit_multiplier")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| {
            if fallback_mult.is_finite() && fallback_mult > 0.0 {
                fallback_mult
            } else {
                1.0
            }
        });
    let price_local = vp
        .get("current_price_local")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0);
    let fx = vp
        .get("fx_rate_to_reporting")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0);
    let rep_mv = vp
        .get("reporting_market_value")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0);

    let mark_from_price = price_local.zip(fx).map(|(p, r)| p * mult * r);
    let mark_from_mv = rep_mv.filter(|_| qty > 0.0).map(|mv| mv / qty);

    match (mark_from_price, mark_from_mv) {
        (Some(mp), Some(mm)) => {
            if (mp - mm).abs() > (mp * 1e-4).max(1e-3) {
                return Err(format!(
                    "Inconsistent valuation mark ({mp:.4} from price×multiplier×FX vs {mm:.4} from reporting_market_value/quantity)."
                ));
            }
            Ok(Some(mp))
        }
        (Some(mp), None) => Ok(Some(mp)),
        (None, Some(mm)) => Ok(Some(mm)),
        (None, None) => Ok(None),
    }
}

fn position_mark_in_ccy(
    run: &AnalysisRunRecord,
    p: &nami_core::wealth::PositionRecord,
    ccy: &str,
) -> std::result::Result<Option<f64>, String> {
    let eff_mult = if p.unit_multiplier.is_finite() && p.unit_multiplier > 0.0 {
        p.unit_multiplier
    } else {
        1.0
    };
    if let Some(mp) = p.manual_price.filter(|v| v.is_finite() && *v > 0.0) {
        let local_unit = mp * eff_mult;
        return match convert_amount_via_run_fx(run, local_unit, &p.currency, ccy) {
            Some(v) => Ok(Some(v)),
            None => Err(format!(
                "Pinned FX conversion from {} to {ccy} unavailable for `{}` manual mark price.",
                p.currency, p.ticker
            )),
        };
    }
    if let Some(mv) = p.manual_market_value.filter(|v| v.is_finite() && *v > 0.0) {
        if p.quantity > 0.0 {
            let local_unit = mv / p.quantity;
            return match convert_amount_via_run_fx(run, local_unit, &p.currency, ccy) {
                Some(v) => Ok(Some(v)),
                None => Err(format!(
                    "Pinned FX conversion from {} to {ccy} unavailable for `{}` manual market value.",
                    p.currency, p.ticker
                )),
            };
        }
    }
    // Resolve dated position mark from normal MTM valuation path (`payload["valuation_positions"]`)
    // strictly by identity: position_id -> instrument_id (+account) -> ticker+account -> unique ticker!
    if let Some(arr) = run
        .payload
        .get("valuation_positions")
        .and_then(|v| v.as_array())
    {
        let mut matched: Vec<&serde_json::Value> = Vec::new();
        if !p.position_id.is_empty() {
            matched = arr
                .iter()
                .filter(|vp| {
                    vp.get("position_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| id == p.position_id)
                })
                .collect();
        }
        if matched.is_empty() {
            if let Some(ref iid) = p.instrument_id {
                matched = arr
                    .iter()
                    .filter(|vp| {
                        vp.get("instrument_id")
                            .and_then(|v| v.as_str())
                            .is_some_and(|id| id == iid)
                            && (p.account.is_none()
                                || vp.get("account").and_then(|v| v.as_str())
                                    == p.account.as_deref())
                    })
                    .collect();
            }
        }
        if matched.is_empty() {
            if let Some(ref acct) = p.account {
                matched = arr
                    .iter()
                    .filter(|vp| {
                        vp.get("ticker")
                            .and_then(|v| v.as_str())
                            .is_some_and(|tk| tk.eq_ignore_ascii_case(&p.ticker))
                            && vp
                                .get("account")
                                .and_then(|v| v.as_str())
                                .is_some_and(|a| a.eq_ignore_ascii_case(acct))
                    })
                    .collect();
            }
        }
        if matched.is_empty() {
            let by_tk: Vec<&serde_json::Value> = arr
                .iter()
                .filter(|vp| {
                    vp.get("ticker")
                        .and_then(|v| v.as_str())
                        .is_some_and(|tk| tk.eq_ignore_ascii_case(&p.ticker))
                })
                .collect();
            if by_tk.len() == 1 {
                matched = by_tk;
            } else if by_tk.len() > 1 {
                let mut distinct_marks: Vec<f64> = Vec::new();
                for vp in &by_tk {
                    if let Some(m) =
                        extract_valued_position_unit_mark_in_run_ccy(vp, p.quantity, eff_mult)?
                    {
                        if !distinct_marks
                            .iter()
                            .any(|prev| (*prev - m).abs() <= (m * 1e-4).max(1e-4))
                        {
                            distinct_marks.push(m);
                        }
                    }
                }
                if distinct_marks.len() > 1 {
                    return Err(format!(
                        "Ambiguous valuation_positions marks for `{}` across {} rows without a matching position_id.",
                        p.ticker,
                        by_tk.len()
                    ));
                } else if distinct_marks.len() == 1 {
                    return match convert_amount_via_run_fx(
                        run,
                        distinct_marks[0],
                        &run.reporting_currency,
                        ccy,
                    ) {
                        Some(v) => Ok(Some(v)),
                        None => Err(format!(
                            "Pinned FX conversion from {} to {ccy} unavailable for `{}` valuation mark.",
                            run.reporting_currency, p.ticker
                        )),
                    };
                }
            }
        }
        if matched.len() == 1 {
            if let Some(m_run_ccy) =
                extract_valued_position_unit_mark_in_run_ccy(matched[0], p.quantity, eff_mult)?
            {
                return match convert_amount_via_run_fx(
                    run,
                    m_run_ccy,
                    &run.reporting_currency,
                    ccy,
                ) {
                    Some(v) => Ok(Some(v)),
                    None => Err(format!(
                        "Pinned FX conversion from {} to {ccy} unavailable for `{}` valuation mark.",
                        run.reporting_currency, p.ticker
                    )),
                };
            }
        } else if matched.len() > 1 {
            return Err(format!(
                "Ambiguous valuation_positions entries for `{}` (position `{}`).",
                p.ticker, p.position_id
            ));
        }
    }
    if let Some(pm) = run
        .payload
        .get("pinned_marks")
        .and_then(|v| v.get(&p.ticker))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return match convert_amount_via_run_fx(run, pm * eff_mult, &run.reporting_currency, ccy) {
            Some(v) => Ok(Some(v)),
            None => Err(format!(
                "Pinned FX conversion from {} to {ccy} unavailable for `{}` pinned mark.",
                run.reporting_currency, p.ticker
            )),
        };
    }
    Ok(None)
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
        if (sec.3 + cash.3).abs() > 1e-6 {
            continue;
        }
        if sec.1 <= 1e-8 {
            continue;
        }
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

/// Compute a canonical SHA-256 digest binding the exact account split, instrument identities,
/// explicit fees, currency, and account-level verification status. Two plans with identical
/// portfolio weights but different fees (`S$1+S$2` vs `S$1+S$3`) or different equal-fee splits
/// (`Acct X 29` vs `Acct X 15 + Acct Y 14`) ALWAYS produce distinct `account_plan_digest` values.
#[allow(clippy::too_many_arguments)]
pub fn compute_account_plan_digest(
    ticker: &str,
    proceeds_ticker: &str,
    direction: &str,
    exact_holding_fraction: Option<f64>,
    currency: &str,
    account_legs: &[SizingAccountLeg],
    fee_summary: Option<&SizingFeeSummary>,
    verified_account_level: bool,
) -> String {
    let mut sorted_legs: Vec<&SizingAccountLeg> = account_legs.iter().collect();
    sorted_legs.sort_by(|a, b| {
        (
            a.account_id.to_ascii_lowercase(),
            a.instrument_id
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase(),
            a.account_label.to_ascii_lowercase(),
        )
            .cmp(&(
                b.account_id.to_ascii_lowercase(),
                b.instrument_id
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase(),
                b.account_label.to_ascii_lowercase(),
            ))
    });
    let payload = serde_json::json!({
        "ticker": ticker,
        "proceeds_ticker": proceeds_ticker,
        "direction": direction,
        "exact_holding_fraction": exact_holding_fraction.map(|f| format!("{f:.12}")).unwrap_or_default(),
        "currency": currency,
        "verified_account_level": verified_account_level,
        "account_legs": sorted_legs.iter().map(|l| serde_json::json!({
            "account_id": l.account_id,
            "instrument_id": l.instrument_id,
            "starting_shares": format!("{:.6}", l.starting_shares),
            "locked_shares": format!("{:.6}", l.locked_shares),
            "delta_shares": format!("{:.6}", l.delta_shares),
            "ending_shares": format!("{:.6}", l.ending_shares),
            "gross": format!("{:.6}", l.gross_value_reporting),
            "fee": format!("{:.6}", l.explicit_fee_reporting),
            "net_cash": format!("{:.6}", l.net_cash_delta_reporting),
            "fee_known": l.fee_known,
            "used": l.used,
        })).collect::<Vec<_>>(),
        "fee_summary": fee_summary.map(|f| serde_json::json!({
            "currency": f.currency,
            "gross": format!("{:.6}", f.gross_transfer_reporting),
            "total_fee": format!("{:.6}", f.total_fee_reporting),
            "net_cash": format!("{:.6}", f.net_cash_delta_reporting),
            "opening_nav": format!("{:.6}", f.opening_nav_reporting),
            "post_fee_nav": format!("{:.6}", f.post_fee_nav_reporting),
            "fee_applied": f.fee_applied,
            "fee_schedule_complete": f.fee_schedule_complete,
            "gross_only_preview": f.gross_only_preview,
        })),
    });
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    format!("acctplan:{}", hex::encode(hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
fn compute_preview_id_and_digest(
    comparison_id: Option<&str>,
    ticker: &str,
    proceeds_ticker: &str,
    direction: &str,
    size_unit: &str,
    size_value: f64,
    exact_holding_fraction: f64,
    currency: &str,
    proposed_weights: &IndexMap<String, f64>,
    account_plan_digest: &str,
    parent_run_ids: &[String],
    predicted_effects: &IndexMap<String, f64>,
) -> (String, String) {
    let payload = serde_json::json!({
        "comparison_id": comparison_id.unwrap_or(""),
        "ticker": ticker,
        "proceeds_ticker": proceeds_ticker,
        "direction": direction,
        "size_unit": size_unit,
        "size_value": format!("{size_value:.10}"),
        "exact_holding_fraction": format!("{exact_holding_fraction:.12}"),
        "currency": currency,
        "proposed_weights": proposed_weights.iter().map(|(k, v)| (k.clone(), format!("{v:.10}"))).collect::<IndexMap<_, _>>(),
        "account_plan_digest": account_plan_digest,
        "parent_run_ids": parent_run_ids,
        "predicted_effects": predicted_effects.iter().map(|(k, v)| (k.clone(), format!("{v:.6}"))).collect::<IndexMap<_, _>>(),
    });
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    let digest_hex = hex::encode(hasher.finalize());
    (
        format!("pv_{}", &digest_hex[..16]),
        format!("sha256:{digest_hex}"),
    )
}

#[allow(clippy::too_many_arguments)]
fn unsupported_sizing_result(
    ticker: String,
    proceeds: String,
    unit: String,
    inc: f64,
    objective: String,
    direction: String,
    ccy: &str,
    lang: &str,
    reasons: Vec<String>,
    missing_inputs: Vec<String>,
    status: &str,
    proof_status: &str,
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
    let data_completeness = if proof_status == "missing_data" {
        "missing_marks".to_string()
    } else {
        "complete".to_string()
    };
    PositionSizingResult {
        status: status.to_string(),
        ticker,
        proceeds_ticker: proceeds.clone(),
        size_unit: unit,
        increment: inc,
        objective,
        direction,
        lot_size: None,
        current_example_size: None,
        current_example_feasible: None,
        continuous_min: None,
        continuous_max: None,
        discrete_min: None,
        discrete_max: None,
        intervals: Vec::new(),
        feasible_sizes: Vec::new(),
        disconnected_intervals: Vec::new(),
        lower_binding_constraint: None,
        upper_binding_constraint: None,
        all_bounds: Vec::new(),
        recommended_point: None,
        upper_boundary_point: None,
        current_example_point: None,
        selected_preview: None,
        adjacent_excluded: Vec::new(),
        neighbor_comparisons: Vec::new(),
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
        search_coverage: "unsupported".to_string(),
        search_bound_note: None,
        proof_status: proof_status.to_string(),
        fee_model_note: None,
        opening_cash_weight_pct: None,
        reference_total_shares: None,
        unit_price_reporting: None,
        preview_id: None,
        preview_digest: None,
        confirmable: false,
        warnings: Vec::new(),
        active_request: None,
        non_monotonic_note: None,
        data_completeness,
        account_feasibility: "not_applicable".to_string(),
        work_steps_evaluated: None,
    }
}

/// Compute the authoritative continuous & discrete feasible position sizes, account legs, explicit
/// fees, disconnected intervals, neighbor comparisons, relaxation suggestions when infeasible,
/// and a server-signed zero-cost multi-market test offer.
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
    let objective = if req.objective.trim().is_empty() {
        "smallest_change".to_string()
    } else {
        req.objective.trim().to_ascii_lowercase()
    };
    let req_dir_raw = req
        .direction
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "trim" || s == "add");

    // 0. Reject explicit invalid increment (zero, negative, NaN) — NEVER silently coerce to 0.01!
    if let Some(ref err_msg) = req.invalid_increment_error {
        return unsupported_sizing_result(
            req.ticker.clone().unwrap_or_else(|| "Position".to_string()),
            req.proceeds_ticker
                .clone()
                .unwrap_or_else(|| "CASH-USD".to_string()),
            unit,
            0.0,
            objective,
            req_dir_raw.unwrap_or_else(|| "trim".to_string()),
            ccy,
            lang,
            vec![err_msg.clone()],
            vec!["Strictly positive sizing increment in the requested unit".to_string()],
            "unsupported",
            "unsupported",
        );
    }
    if let Some(raw_inc) = req.increment {
        if !raw_inc.is_finite() || raw_inc <= 0.0 {
            return unsupported_sizing_result(
                req.ticker.clone().unwrap_or_else(|| "Position".to_string()),
                req.proceeds_ticker
                    .clone()
                    .unwrap_or_else(|| "CASH-USD".to_string()),
                unit,
                0.0,
                objective,
                req_dir_raw.unwrap_or_else(|| "trim".to_string()),
                ccy,
                lang,
                vec![format!(
                    "Invalid sizing increment ({raw_inc}): increment must be strictly positive."
                )],
                vec!["Strictly positive sizing increment".to_string()],
                "unsupported",
                "unsupported",
            );
        }
    }

    let inc = req.increment.unwrap_or(match unit.as_str() {
        "cash" => {
            if ccy.eq_ignore_ascii_case("JPY") {
                1.0
            } else {
                0.01
            }
        }
        "shares" | "lots" => 1.0,
        _ => 0.01,
    });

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
            req_dir_raw.unwrap_or_else(|| "trim".to_string()),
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
            "missing_data",
        );
    }

    // Fail closed on any unknown active rule kind BEFORE computing any pass!
    for r in &enabled_rules {
        if !matches!(
            r.kind.as_str(),
            "min_savings"
                | "min_delta_vs_baseline"
                | "max_upside_cost"
                | "max_drag_vs_baseline"
                | "max_regret"
                | "min_absolute_pnl"
        ) {
            return unsupported_sizing_result(
                req.ticker.clone().unwrap_or_else(|| "Position".to_string()),
                req.proceeds_ticker
                    .clone()
                    .unwrap_or_else(|| "CASH-USD".to_string()),
                unit,
                inc,
                objective,
                req_dir_raw.unwrap_or_else(|| "trim".to_string()),
                ccy,
                lang,
                vec![format!(
                    "Active threshold rule '{}' uses unsupported kind '{}' and cannot be evaluated safely.",
                    r.label, r.kind
                )],
                vec![format!("Supported threshold rule kind (got '{}')", r.kind)],
                "unsupported",
                "unsupported",
            );
        }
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
                req_dir_raw.unwrap_or_else(|| "trim".to_string()),
                ccy,
                lang,
                vec![reason],
                missing,
                "unsupported",
                "unsupported",
            );
        }
    };

    let ref_is_trim = w_base >= w_alt;
    let direction = req_dir_raw.unwrap_or_else(|| {
        if ref_is_trim {
            "trim".to_string()
        } else {
            "add".to_string()
        }
    });
    let is_trim = direction != "add";
    let dir_sign_vs_ref = if is_trim == ref_is_trim { 1.0 } else { -1.0 };

    // 2. Convert cash-unit request parameters if pinned in a different currency (`size_currency`),
    //    then resolve quantity accounts, locks, exact LCM lot steps, unit marks, and fee completeness!
    let mut effective_req = req.clone();
    let mut inc = inc;
    if unit == "cash" {
        if let Some(ref orig_sz_ccy) = req.size_currency {
            if !orig_sz_ccy.eq_ignore_ascii_case(ccy) {
                let Some(fx_mult) = convert_amount_via_run_fx(base_sample, 1.0, orig_sz_ccy, ccy)
                else {
                    return unsupported_sizing_result(
                        ticker,
                        proceeds_ticker,
                        unit,
                        inc,
                        objective,
                        direction,
                        ccy,
                        lang,
                        vec![format!(
                            "Pinned FX conversion from {orig_sz_ccy} to {ccy} is unavailable for cash sizing inputs."
                        )],
                        vec![format!("Pinned FX rate {orig_sz_ccy}/{ccy}")],
                        "incomplete",
                        "missing_data",
                    );
                };
                if let Some(pv) = effective_req.preview_size {
                    effective_req.preview_size = Some(clean_zero(pv * fx_mult));
                }
                if let Some(i_v) = effective_req.increment {
                    let conv_i = clean_zero(i_v * fx_mult);
                    effective_req.increment = Some(conv_i);
                    inc = conv_i;
                }
                if let Some(lo) = effective_req.min_bound {
                    effective_req.min_bound = Some(clean_zero(lo * fx_mult));
                }
                if let Some(hi) = effective_req.max_bound {
                    effective_req.max_bound = Some(clean_zero(hi * fx_mult));
                }
                effective_req.compare_sizes = effective_req
                    .compare_sizes
                    .iter()
                    .map(|v| clean_zero(*v * fx_mult))
                    .collect();
                effective_req.size_currency = Some(ccy.to_string());
            }
        }
    }
    let req = &effective_req;

    let sleeve_value_ccy = run_nav_in_ccy(base_sample, ccy).map(|n| w_base * n);
    let acct_bundle = match resolve_quantity_accounts(
        base_sample,
        &ticker,
        &proceeds_ticker,
        req,
        &unit,
        inc,
        sleeve_value_ccy,
        is_trim,
        ccy,
        lang,
    ) {
        Ok(b) => b,
        Err((reason, missing, proof, data_comp)) => {
            let mut res = unsupported_sizing_result(
                ticker,
                proceeds_ticker,
                unit,
                inc,
                objective,
                direction,
                ccy,
                lang,
                vec![reason],
                missing,
                if proof == "missing_data" {
                    "incomplete"
                } else {
                    "unsupported"
                },
                proof,
            );
            res.data_completeness = data_comp.to_string();
            return res;
        }
    };
    let resolved_accounts = acct_bundle.accounts;
    let any_fee_known = acct_bundle.any_fee_known;
    let all_usable_fees_known = acct_bundle.all_usable_fees_known;
    let missing_fee_account_labels = acct_bundle.missing_fee_account_labels;
    let unit_price_opt = acct_bundle.mark_price;

    let requires_share_quantities = matches!(unit.as_str(), "shares" | "lots");
    if requires_share_quantities && resolved_accounts.is_empty() {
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
            unit,
            inc,
            objective,
            direction,
            ccy,
            lang,
            vec![reason],
            vec![format!(
                "Actual share count, exchange lot size, and per-share price for {ticker}"
            )],
            "unsupported",
            "unsupported",
        );
    }

    if unit == "lots" && req.lot_size.is_none() {
        return unsupported_sizing_result(
            ticker,
            proceeds_ticker,
            unit,
            inc,
            objective,
            direction,
            ccy,
            lang,
            vec![if lang == "ja" {
                "単元での算出には1単元の株数が必要です（例:「100株単元で」）。1株単元とは仮定しません。".to_string()
            } else {
                "Sizing in lots needs the number of shares per lot (e.g. \"100-share lots\"); Nami never assumes one-share lots."
                    .to_string()
            }],
            vec!["Shares per exchange lot (lot_size)".to_string()],
            "incomplete",
            "missing_data",
        );
    }

    let total_shares_opt: Option<f64> = if !resolved_accounts.is_empty() {
        let s: f64 = resolved_accounts.iter().map(|a| a.total_shares).sum();
        (s > 0.0).then_some(s)
    } else {
        None
    };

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

        // Best portfolio P&L across ALL rows in column `ci`, so `max_regret` evaluates against
        // the FULL agreed comparison universe!
        let mut best_universe_pct: Option<f64> = None;
        let mut best_universe_rep: Option<f64> = None;
        let mut universe_complete = true;
        for ri in 0..matrix.rows.len() {
            let cell_opt = matrix
                .cells
                .iter()
                .find(|c| c.row_idx == ri && c.col_idx == ci);
            let Some(cell) = cell_opt else {
                universe_complete = false;
                continue;
            };
            if cell.status != "present" {
                universe_complete = false;
                continue;
            }
            let Some(rid) = cell.run_id.as_deref() else {
                universe_complete = false;
                continue;
            };
            let Some(rr) = run_map.get(rid).copied() else {
                universe_complete = false;
                continue;
            };
            let Some(rp) = run_total_pnl(rr) else {
                universe_complete = false;
                continue;
            };
            let rrep = run_nav_in_ccy(rr, ccy).map(|n| rp * n);
            best_universe_pct = Some(best_universe_pct.map(|b| b.max(rp)).unwrap_or(rp));
            if let Some(rv) = rrep {
                best_universe_rep = Some(best_universe_rep.map(|b| b.max(rv)).unwrap_or(rv));
            }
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
                slope_pct_per_pct_holding: (obs_delta_pct / ref_size_pct) * dir_sign_vs_ref,
                slope_rep_per_pct_holding: (ref_delta_rep / ref_size_pct) * dir_sign_vs_ref,
                best_universe_pnl_pct: best_universe_pct,
                best_universe_pnl_rep: best_universe_rep,
                universe_complete,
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
            direction,
            ccy,
            lang,
            precond_reasons,
            missing_inputs,
            "unsupported",
            "unsupported",
        );
    }

    let nav_ccy_val = nav_anchor_ccy.unwrap_or(100_000.0);
    let lot_size_eff = req
        .lot_size
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);

    // Exact conversion factor from canonical `x` (% of original holding, 0..=100) to requested `unit`:
    //   - pct_of_holding: 1.0
    //   - weight_pp:      w_base (e.g. 10% of 30% holding = 3.0 pp)
    //   - cash:           (w_base * nav_ccy) / 100.0 (e.g. 10% of S$30,000 = S$3,000)
    //   - shares:         total_shares / 100.0 (e.g. 10% of 300 shares = 30 shares)
    //   - lots:           total_shares / (100.0 * lot_size) (e.g. 10% of 300 sh / 10-sh lot = 3 lots)
    let unit_per_pct_holding = match unit.as_str() {
        "weight_pp" => w_base,
        "cash" => (w_base * nav_ccy_val) / 100.0,
        "shares" => total_shares_opt.unwrap_or(0.0) / 100.0,
        "lots" => total_shares_opt.unwrap_or(0.0) / (100.0 * lot_size_eff),
        _ => 1.0,
    };
    if !unit_per_pct_holding.is_finite() || unit_per_pct_holding <= 0.0 {
        return unsupported_sizing_result(
            ticker,
            proceeds_ticker,
            unit,
            inc,
            objective,
            direction,
            ccy,
            lang,
            vec![
                "Zero base position weight, share quantity, or NAV cannot be converted to sizing units."
                    .to_string(),
            ],
            vec!["Positive base position weight, share quantity, and pinned NAV".to_string()],
            "unsupported",
            "unsupported",
        );
    }

    // Physical inventory domain in canonical `x` (% of row 0's original holding, strictly >= 0):
    let base_cash_w = base_sample
        .holdings_weights
        .get(&proceeds_ticker)
        .copied()
        .unwrap_or(0.0);
    let max_inventory_x = if is_trim {
        if !resolved_accounts.is_empty() {
            let total_avail: f64 = resolved_accounts.iter().map(|a| a.available_shares).sum();
            let total_sh = total_shares_opt.unwrap_or(1.0);
            ((total_avail / total_sh) * 100.0).clamp(0.0, 100.0)
        } else {
            100.0
        }
    } else if w_base > 1e-8 {
        ((base_cash_w / w_base) * 100.0).max(0.0)
    } else {
        0.0
    };
    let phys_lo_x = req
        .min_bound
        .map(|b| (b / unit_per_pct_holding).max(0.0))
        .unwrap_or(0.0);
    let phys_hi_x = req
        .max_bound
        .map(|b| (b / unit_per_pct_holding).min(max_inventory_x))
        .unwrap_or(max_inventory_x);

    // Fee model & completeness contract (Phase 80):
    // - Never assume a missing fee is $0 or let an unknown-fee account win the DP.
    // - Explicit Some(0.0) counts as known (`fee_known = true`).
    // - Missing fees under `include_fees = true` fail closed unless `gross_only_if_fees_missing = true`,
    //   which returns an explicitly labeled gross-only estimate with NO after-fee confirmation.
    let opening_cash_rep = clean_zero(base_cash_w * nav_ccy_val);
    let missing_required_fees =
        req.include_fees && !resolved_accounts.is_empty() && !all_usable_fees_known;
    let missing_weight_only_fees = req.include_fees && resolved_accounts.is_empty();
    let missing_fees_any = missing_required_fees || missing_weight_only_fees;
    let gross_only_preview = missing_fees_any && req.gross_only_if_fees_missing;
    let fees_missing_blocked = missing_fees_any && !req.gross_only_if_fees_missing;
    let partial_fees_attached_without_flag =
        !req.include_fees && any_fee_known && !all_usable_fees_known;
    let apply_fees = !resolved_accounts.is_empty()
        && ((req.include_fees && !gross_only_preview) || (any_fee_known && all_usable_fees_known));

    let fee_model_note = if gross_only_preview {
        let missing_lbl = if missing_fee_account_labels.is_empty() {
            String::new()
        } else {
            format!(" ({})", missing_fee_account_labels.join(", "))
        };
        let note = if lang == "ja" {
            format!(
                "グロス推計プレビュー（手数料控除後の確定不可）: 口座ごとの明示的手数料が未設定のため{missing_lbl}、手数料控除前の参考値として表示しています。"
            )
        } else {
            format!(
                "Gross-only estimate (after-fee confirmation disabled): explicit fee schedules are missing{missing_lbl}, so fees are not deducted and this preview cannot be confirmed as after-fee verified."
            )
        };
        warnings.push(note.clone());
        Some(note)
    } else if fees_missing_blocked {
        let missing_lbl = if missing_fee_account_labels.is_empty() {
            "all accounts".to_string()
        } else {
            missing_fee_account_labels.join(", ")
        };
        let note = if lang == "ja" {
            format!(
                "明示的手数料テーブルが不足しているため（未設定: {missing_lbl}）、手数料控除後の適合判定と実行確定をブロックしました。各口座の手数料（無料の場合は明示的に 0）を設定するか、グロス参考プレビュー（gross_only_if_fees_missing）を選択してください。"
            )
        } else {
            format!(
                "Missing explicit fee schedule for {missing_lbl}; Nami never assumes missing fees are zero and blocks after-fee confirmation. Supply explicit fees (use 0 for commission-free accounts) or opt in to a non-confirmable gross-only estimate."
            )
        };
        warnings.push(note.clone());
        Some(note)
    } else if partial_fees_attached_without_flag {
        let note = format!(
            "Partial fee schedule detected (missing fees on: {}); fees are not assumed zero.",
            missing_fee_account_labels.join(", ")
        );
        warnings.push(note.clone());
        Some(note)
    } else if apply_fees && all_usable_fees_known {
        Some(if lang == "ja" {
            "口座ごとの明示的手数料を初期資産に対して各排反シナリオで1回ずつ控除しています（ウェイト再正規化で手数料を隠しません）。".to_string()
        } else {
            "Explicit per-account fees are deducted once per mutually exclusive scenario against unchanged initial wealth (never hidden by weight renormalization).".to_string()
        })
    } else {
        None
    };

    if req.weight_only_research && !resolved_accounts.is_empty() {
        warnings.push(if lang == "ja" {
            "ウェイト専用リサーチモード: 口座別のロック・単元・株数制約を意図的に適用していません（実行不可の参考試算）。".to_string()
        } else {
            "Weight-only research mode: account share locks, lot steps, and per-account fees are intentionally bypassed (non-executable research estimate).".to_string()
        });
    }

    // Build exact bounded multi-account DP for EVERY input unit on a quantity-backed book
    // unless the caller explicitly opted into purely weight-based research!
    let use_account_dp = !resolved_accounts.is_empty() && !req.weight_only_research;
    let account_dp: Option<AccountDpTable> = if use_account_dp {
        // Every order is a whole number of account steps, so their common divisor is the finest
        // share count any split can reach.
        let steps: Vec<f64> = resolved_accounts.iter().map(|a| a.step_shares).collect();
        let q = match detect_exact_quantum(&steps) {
            Ok(qv) => qv,
            Err(err_msg) => {
                return unsupported_sizing_result(
                    ticker,
                    proceeds_ticker,
                    unit,
                    inc,
                    objective,
                    direction,
                    ccy,
                    lang,
                    vec![err_msg],
                    vec!["Supported fractional precision (multiples of 0.0001 shares)".to_string()],
                    "unsupported",
                    "unsupported",
                );
            }
        };
        let cap_u = if !is_trim {
            let max_add_sh = total_shares_opt.unwrap_or(0.0) * (max_inventory_x / 100.0);
            Some(((max_add_sh / q) + 1e-9).floor().max(0.0) as usize)
        } else {
            None
        };
        Some(AccountDpTable::build(
            &resolved_accounts,
            q,
            cap_u,
            is_trim,
            apply_fees,
            req.include_fees && !gross_only_preview,
            opening_cash_rep,
        ))
    } else {
        None
    };

    // Exact share-count -> active-unit converter (NEVER returns raw shares as cash/pct/pp!)
    let shares_to_unit = |sh: f64| -> f64 {
        match unit.as_str() {
            "lots" => clean_zero(sh / lot_size_eff),
            "shares" => clean_zero(sh),
            "pct_of_holding" => clean_zero((sh / total_shares_opt.unwrap_or(1.0)) * 100.0),
            "weight_pp" => clean_zero((sh / total_shares_opt.unwrap_or(1.0)) * w_base * 100.0),
            "cash" => clean_zero((sh / total_shares_opt.unwrap_or(1.0)) * w_base * nav_ccy_val),
            _ => clean_zero(sh),
        }
    };
    let enforce_unit_step_grid = match unit.as_str() {
        "shares" | "lots" => true,
        _ => !use_account_dp || req.increment.is_some(),
    };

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
                        direction,
                        ccy,
                        lang,
                        vec![format!(
                            "Pinned FX conversion from {orig_ccy} to {ccy} is unavailable for rule '{}'.",
                            rule.label
                        )],
                        vec![format!("Pinned FX rate {orig_ccy}/{ccy}")],
                        "incomplete",
                        "missing_data",
                    );
                }
            }
        } else {
            rule.threshold_value
        };

        let mut localized_rule = rule.clone();
        localized_rule.label = localize_threshold_rule_label(rule, eff_threshold, ccy, lang);

        let mut target_cols: Vec<usize> = Vec::new();
        let mut absent_markets: Vec<&str> = Vec::new();
        for ck in &rule.market_col_keys {
            match matrix.cols.iter().position(|c| &c.key == ck) {
                Some(ci) if target_cols.contains(&ci) => {}
                Some(ci) => target_cols.push(ci),
                None => absent_markets.push(ck),
            }
        }
        for rid in &rule.market_run_ids {
            match matrix
                .cells
                .iter()
                .find(|c| c.run_id.as_deref() == Some(rid.as_str()))
            {
                Some(cell) if target_cols.contains(&cell.col_idx) => {}
                Some(cell) => target_cols.push(cell.col_idx),
                None => absent_markets.push(rid),
            }
        }
        for id in &absent_markets {
            has_missing_required_market = true;
            missing_market_reasons.push(format!(
                "Market '{id}' named by rule '{}' is not in the selected cases.",
                localized_rule.label
            ));
        }
        if target_cols.is_empty() && absent_markets.is_empty() {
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
        if target_cols.is_empty() && absent_markets.is_empty() {
            has_missing_required_market = true;
            missing_market_reasons.push(format!(
                "No market matching rule '{}' is present in the selected cases.",
                localized_rule.label
            ));
        } else {
            for ci in target_cols {
                if let Some(ev) = market_evidence.get(&ci) {
                    if rule.kind == "max_regret" && !ev.universe_complete {
                        has_missing_required_market = true;
                        missing_market_reasons.push(format!(
                            "Incomplete portfolio universe under '{}' prevents certifying max regret.",
                            ev.col_label
                        ));
                    } else {
                        present_cols.push(ci);
                    }
                } else {
                    has_missing_required_market = true;
                    let lbl = matrix
                        .cols
                        .get(ci)
                        .map(|c| c.label.clone())
                        .unwrap_or_else(|| format!("Market {}", ci + 1));
                    missing_market_reasons.push(format!(
                        "Missing or conflicting case under '{lbl}' required by rule '{}'.",
                        localized_rule.label
                    ));
                }
            }
        }

        resolved_rules.push(ResolvedRuleTarget {
            rule: localized_rule,
            eff_threshold,
            target_col_indices: present_cols,
        });
    }

    // 5. Derive gross (pre-fee) continuous linear bounds in canonical `x` (% of original holding)
    //    using the FULL agreed comparison universe for `max_regret`!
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
                                ev.ref_delta_rep * dir_sign_vs_ref,
                                ev.ref_delta_pct * dir_sign_vs_ref,
                                &rt.rule.unit,
                                ccy
                            ),
                            ref_size_pct,
                            format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                            req_x
                        );
                        ("lower", Some(req_x), eq_str)
                    } else if slope < -1e-12 {
                        let req_x = thr / slope;
                        if req_x < phys_lo_x - 1e-12 {
                            (
                                "infeasible",
                                None,
                                format!(
                                    "Negative effect ({}) cannot achieve min savings {}",
                                    format_signed_money_or_unit(
                                        ev.ref_delta_rep * dir_sign_vs_ref,
                                        ev.ref_delta_pct * dir_sign_vs_ref,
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
                                        ev.ref_delta_rep * dir_sign_vs_ref,
                                        ev.ref_delta_pct * dir_sign_vs_ref,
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
                "max_upside_cost" | "max_drag_vs_baseline" => {
                    if slope >= -1e-12 {
                        (
                            "unconstrained",
                            None,
                            format!(
                                "No upside cost under {} ({} >= 0), satisfies cap {}",
                                ev.col_label,
                                format_signed_money_or_unit(
                                    ev.ref_delta_rep * dir_sign_vs_ref,
                                    ev.ref_delta_pct * dir_sign_vs_ref,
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
                                    "reporting_money" =>
                                        (-ev.ref_delta_rep * dir_sign_vs_ref).max(0.0),
                                    "pct_points" =>
                                        (-ev.ref_delta_pct * dir_sign_vs_ref * 100.0).max(0.0),
                                    _ => (-ev.ref_delta_pct * dir_sign_vs_ref).max(0.0),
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
                "max_regret" => {
                    // Full comparison universe regret:
                    //   regret(ci, x) = max(best_other_pnl(ci) - (base_pnl(ci) + slope * x), 0) <= thr
                    //   <=> slope * x >= (best_other_pnl(ci) - base_pnl(ci)) - thr
                    let best_universe = match rt.rule.unit.as_str() {
                        "reporting_money" => ev.best_universe_pnl_rep.unwrap_or(ev.base_pnl_rep),
                        "pct_points" => ev.best_universe_pnl_pct.unwrap_or(ev.base_pnl_pct) * 100.0,
                        _ => ev.best_universe_pnl_pct.unwrap_or(ev.base_pnl_pct),
                    };
                    let rhs = (best_universe - base_val) - thr;
                    if slope > 1e-12 {
                        let req_x = (rhs / slope).max(0.0);
                        (
                            "lower",
                            Some(req_x),
                            format!(
                                "best_universe_pnl - (base + slope × x) <= {}  ⇒  x >= {:.6}%",
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                req_x
                            ),
                        )
                    } else if slope < -1e-12 {
                        let max_x = rhs / slope;
                        if max_x < phys_lo_x - 1e-12 {
                            (
                                "infeasible",
                                None,
                                format!(
                                    "Regret against best universe portfolio under {} exceeds {}",
                                    ev.col_label,
                                    format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                                ),
                            )
                        } else {
                            (
                                "upper",
                                Some(max_x),
                                format!(
                                    "best_universe_pnl - (base + slope × x) <= {}  ⇒  x <= {:.6}%",
                                    format_threshold_val(Some(thr), &rt.rule.unit, ccy),
                                    max_x
                                ),
                            )
                        }
                    } else if rhs <= 1e-9 {
                        (
                            "unconstrained",
                            None,
                            format!(
                                "Zero slope under {} satisfies max regret cap {}",
                                ev.col_label,
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                            ),
                        )
                    } else {
                        (
                            "infeasible",
                            None,
                            format!(
                                "Base regret under {} exceeds max regret cap {}",
                                ev.col_label,
                                format_threshold_val(Some(thr), &rt.rule.unit, ccy)
                            ),
                        )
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
                _ => ("infeasible", None, "Unsupported rule kind".to_string()),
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

    // Mark binding lower & upper constraints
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

    // Set when a size passes every limit but its account legs do not add up to the summary: the
    // marks are then the problem, not the limits.
    let blocked_only_by_reconciliation = std::cell::Cell::new(false);

    // Helper: independently evaluate ANY candidate size `size_u` in requested `unit` at FULL precision,
    // checking BOTH financial limits AND step-grid / inventory / account-split / explicit fee constraints!
    let eval_candidate = |size_u: f64, label: String, enforce_grid: bool| -> SizingCandidatePoint {
        // Exact unrounded fraction of original holding (NEVER round through 9.67%!)
        let exact_frac = match unit.as_str() {
            "pct_of_holding" => size_u / 100.0,
            "weight_pp" => (size_u / 100.0) / w_base,
            "cash" => size_u / (w_base * nav_ccy_val),
            "shares" => size_u / total_shares_opt.unwrap_or(1.0),
            "lots" => (size_u * lot_size_eff) / total_shares_opt.unwrap_or(1.0),
            _ => size_u / 100.0,
        };
        let x_pct = exact_frac * 100.0;
        let signed_shift = if is_trim { -1.0 } else { 1.0 };
        let delta_tk_w = signed_shift * w_base * exact_frac;
        let new_tk_w = clean_zero((w_base + delta_tk_w).max(0.0));
        let new_cash_w = clean_zero((base_cash_w - delta_tk_w).max(0.0));

        let converted_pct = clean_zero(x_pct);
        let converted_pp = clean_zero(w_base * exact_frac * 100.0);
        let gross_cash = clean_zero(w_base * exact_frac * nav_ccy_val);
        let shares_cand_opt = total_shares_opt.map(|ts| clean_zero(ts * exact_frac));
        let lots_cand_opt = shares_cand_opt.map(|sh| clean_zero(sh / lot_size_eff));
        let ending_shares_opt = total_shares_opt.map(|ts| {
            let d = shares_cand_opt.unwrap_or(0.0);
            clean_zero((ts + signed_shift * d).max(0.0))
        });

        let mut size_failed_reasons: Vec<String> = Vec::new();
        let mut financial_failed_reasons: Vec<String> = Vec::new();
        let mut nearest_valid_steps: Vec<f64> = Vec::new();

        // Physical inventory & user bounds
        let in_phys = x_pct >= phys_lo_x - 1e-9 && x_pct <= phys_hi_x + 1e-9;
        if !in_phys {
            let phys_lo_u = phys_lo_x * unit_per_pct_holding;
            let phys_hi_u = phys_hi_x * unit_per_pct_holding;
            size_failed_reasons.push(if lang == "ja" {
                format!(
                    "サイズ {} は許容在庫範囲 [{} 〜 {}] の外です。",
                    format_size_display_lang(size_u, &unit, inc, ccy, lang),
                    format_size_display_lang(phys_lo_u, &unit, inc, ccy, lang),
                    format_size_display_lang(phys_hi_u, &unit, inc, ccy, lang)
                )
            } else {
                format!(
                    "Size {} is outside permitted inventory bounds [{} to {}].",
                    format_size_display_lang(size_u, &unit, inc, ccy, lang),
                    format_size_display_lang(phys_lo_u, &unit, inc, ccy, lang),
                    format_size_display_lang(phys_hi_u, &unit, inc, ccy, lang)
                )
            });
        }

        // Step-grid enforcement (Blocker C!)
        let on_step_grid = !enforce_grid || !enforce_unit_step_grid || is_on_step_grid(size_u, inc);
        if !on_step_grid {
            let lo_step = snap_increment(size_u, inc, false).max(0.0);
            let hi_step = snap_increment(size_u, inc, true);
            if lo_step >= phys_lo_x * unit_per_pct_holding - 1e-9 {
                nearest_valid_steps.push(lo_step);
            }
            if hi_step <= phys_hi_x * unit_per_pct_holding + 1e-9
                && !nearest_valid_steps
                    .iter()
                    .any(|v| (*v - hi_step).abs() < 1e-9)
            {
                nearest_valid_steps.push(hi_step);
            }
            let near_str = nearest_valid_steps
                .iter()
                .map(|v| format_size_display_lang(*v, &unit, inc, ccy, lang))
                .collect::<Vec<_>>()
                .join(", ");
            size_failed_reasons.push(if lang == "ja" {
                format!(
                    "サイズ {} は指定刻み幅（{}）上にありません。最寄りの有効ステップ: {}（自動選択はしていません）。",
                    format_size_display_precise(size_u, &unit, inc, ccy, lang),
                    format_size_display_lang(inc, &unit, inc, ccy, lang),
                    near_str
                )
            } else {
                format!(
                    "Size {} is off the required {} step grid. Nearest valid grid steps: {} (neither selected automatically).",
                    format_size_display_precise(size_u, &unit, inc, ccy, lang),
                    format_size_display_lang(inc, &unit, inc, ccy, lang),
                    near_str
                )
            });
        }

        // Account DP reachability, legs, ties, funding & explicit fees
        let mut account_legs: Vec<SizingAccountLeg> = Vec::new();
        let mut tied_account_splits: Vec<String> = Vec::new();
        let mut total_fee_rep = 0.0_f64;
        let mut account_reachable = true;
        let mut fee_known_for_all_used_accounts = true;
        let mut funding_sufficient = true;

        if let Some(ref dp) = account_dp {
            let req_shares = shares_cand_opt.unwrap_or(0.0);
            if let Some(sol) = dp.lookup_shares(req_shares) {
                if sol.unknown_fee_used {
                    fee_known_for_all_used_accounts = false;
                }
                total_fee_rep = if apply_fees {
                    clean_zero(sol.total_fee)
                } else {
                    0.0
                };
                let mut balances_shown = std::collections::HashSet::new();
                for (ai, acc) in resolved_accounts.iter().enumerate() {
                    // A balance shared by several rows is shown once, so totals stay right.
                    let opening_cash = acc
                        .cash_available_reporting
                        .filter(|_| balances_shown.insert(&acc.funding_key));
                    let leg_sh = clean_zero((sol.leg_units[ai] as f64) * dp.quantum);
                    let leg_gross = clean_zero(leg_sh * acc.unit_price_reporting);
                    let leg_used = leg_sh > 1e-9;
                    if leg_used && !acc.fee_known {
                        fee_known_for_all_used_accounts = false;
                    }
                    let leg_fee = if !leg_used || !apply_fees {
                        0.0
                    } else {
                        clean_zero(acc.fee_fixed_reporting + leg_gross * (acc.fee_bps / 10_000.0))
                    };
                    let leg_net = if is_trim {
                        clean_zero(leg_gross - leg_fee)
                    } else {
                        clean_zero(-(leg_gross + leg_fee))
                    };
                    if !is_trim && leg_used {
                        if let Some(acct_cash) = acc.cash_available_reporting {
                            if leg_gross + leg_fee > acct_cash + 1e-6 {
                                funding_sufficient = false;
                                size_failed_reasons.push(if lang == "ja" {
                                    format!(
                                        "口座「{}」の買付必要額 {}（グロス {} + 手数料 {}）が口座内キャッシュ残高 {} を超過しています（口座間の自動資金振替は前提としません）。",
                                        acc.account_label,
                                        format_money(leg_gross + leg_fee, ccy),
                                        format_money(leg_gross, ccy),
                                        format_money(leg_fee, ccy),
                                        format_money(acct_cash, ccy)
                                    )
                                } else {
                                    format!(
                                        "Account '{}' needs {} ({} gross + {} fee), exceeding its available cash {} (cross-account funding is never assumed).",
                                        acc.account_label,
                                        format_money(leg_gross + leg_fee, ccy),
                                        format_money(leg_gross, ccy),
                                        format_money(leg_fee, ccy),
                                        format_money(acct_cash, ccy)
                                    )
                                });
                            }
                        }
                    }
                    account_legs.push(SizingAccountLeg {
                        account_id: acc.account_id.clone(),
                        account_label: acc.account_label.clone(),
                        tax_wrapper: acc.tax_wrapper.clone(),
                        instrument_id: acc.instrument_id.clone(),
                        starting_shares: acc.total_shares,
                        locked_shares: acc.locked_shares,
                        available_shares: acc.available_shares,
                        delta_shares: clean_zero(signed_shift * leg_sh),
                        ending_shares: clean_zero(
                            (acc.total_shares + signed_shift * leg_sh).max(0.0),
                        ),
                        step_shares: acc.step_shares,
                        gross_value_reporting: leg_gross,
                        explicit_fee_reporting: leg_fee,
                        net_cash_delta_reporting: leg_net,
                        used: leg_used,
                        locked_reason: acc.locked_reason.clone(),
                        cash_available_reporting: opening_cash,
                        opening_cash_reporting: opening_cash,
                        ending_cash_reporting: opening_cash.map(|oc| clean_zero(oc + leg_net)),
                        fee_known: acc.fee_known,
                    });
                }
                for tie in &sol.tie_splits {
                    let desc = tie
                        .iter()
                        .enumerate()
                        .filter(|(_, u)| **u > 0)
                        .map(|(ai, u)| {
                            format!(
                                "{}: {:.0}",
                                resolved_accounts[ai].account_label,
                                (*u as f64) * dp.quantum
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" + ");
                    if !desc.is_empty() {
                        tied_account_splits.push(desc);
                    }
                }
            } else {
                account_reachable = false;
                let near_sh = dp.nearest_reachable_shares(req_shares);
                nearest_valid_steps = near_sh.iter().map(|sh| shares_to_unit(*sh)).collect();
                let near_str = nearest_valid_steps
                    .iter()
                    .map(|v| format_size_display_lang(*v, &unit, inc, ccy, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sh_note = if !matches!(unit.as_str(), "shares" | "lots") {
                    format!(" ({req_shares:.2} shares)")
                } else {
                    String::new()
                };
                let searched_shares = (dp.table.len() - 1) as f64 * dp.quantum;
                if dp.bounded_incomplete && req_shares > searched_shares {
                    size_failed_reasons.push(if lang == "ja" {
                        format!(
                            "サイズ {}{sh_note} は探索上限（{searched_shares:.0} 株）を超えるため、口座から供給できるか未確認です。",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang)
                        )
                    } else {
                        format!(
                            "Size {}{sh_note} is beyond the {searched_shares:.0} shares searched, so whether the accounts can supply it is unproved.",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang)
                        )
                    });
                } else if !is_trim && gross_cash > opening_cash_rep - 1e-6 {
                    funding_sufficient = false;
                    size_failed_reasons.push(if lang == "ja" {
                        format!(
                            "サイズ {}{sh_note} の買付はキャッシュ残高（{}）または手数料込み資金枠を超過しています（最寄りの達成可能サイズ: {}）。",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang),
                            format_money(opening_cash_rep, ccy),
                            if near_str.is_empty() { "なし" } else { &near_str }
                        )
                    } else {
                        format!(
                            "Adding {}{sh_note} cannot be funded after fees within available cash {} (nearest reachable sizes: {}).",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang),
                            format_money(opening_cash_rep, ccy),
                            if near_str.is_empty() { "none" } else { &near_str }
                        )
                    });
                } else {
                    size_failed_reasons.push(if lang == "ja" {
                        format!(
                            "サイズ {}{sh_note} は口座別のロック・単元・資金制約の組み合わせでは達成できません（最寄りの達成可能サイズ: {}）。",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang),
                            if near_str.is_empty() { "なし" } else { &near_str }
                        )
                    } else {
                        format!(
                            "Size {}{sh_note} cannot be supplied under current account locks, lot steps, and cash funding (nearest reachable sizes: {}).",
                            format_size_display_precise(size_u, &unit, inc, ccy, lang),
                            if near_str.is_empty() { "none" } else { &near_str }
                        )
                    });
                }
            }
        }

        // Global post-fee cash funding verification for `direction = "add"`!
        if !is_trim && gross_cash + total_fee_rep > opening_cash_rep + 1e-6 {
            funding_sufficient = false;
            size_failed_reasons.push(if lang == "ja" {
                format!(
                    "買付必要額 {}（グロス {} + 手数料 {}）が利用可能なキャッシュ残高 {} を超過しています。",
                    format_money(gross_cash + total_fee_rep, ccy),
                    format_money(gross_cash, ccy),
                    format_money(total_fee_rep, ccy),
                    format_money(opening_cash_rep, ccy)
                )
            } else {
                format!(
                    "Adding {} requires {} ({} gross + {} fee), exceeding opening cash {}.",
                    format_size_display_precise(size_u, &unit, inc, ccy, lang),
                    format_money(gross_cash + total_fee_rep, ccy),
                    format_money(gross_cash, ccy),
                    format_money(total_fee_rep, ccy),
                    format_money(opening_cash_rep, ccy)
                )
            });
        }

        // Missing-fee failure check for used accounts when `include_fees = true`!
        let fee_schedule_complete_for_point = if req.include_fees {
            all_usable_fees_known && fee_known_for_all_used_accounts && !missing_fees_any
        } else {
            !partial_fees_attached_without_flag && fee_known_for_all_used_accounts
        };
        if fees_missing_blocked
            || (req.include_fees && !gross_only_preview && !fee_known_for_all_used_accounts)
        {
            size_failed_reasons.push(if lang == "ja" {
                format!(
                    "使用口座の明示的手数料が未設定のため（{}）、手数料控除後の適合を確定できません。",
                    if missing_fee_account_labels.is_empty() {
                        "全口座".to_string()
                    } else {
                        missing_fee_account_labels.join("・")
                    }
                )
            } else {
                format!(
                    "Explicit fee schedule is missing for {}; cannot verify after-fee feasibility or confirm.",
                    if missing_fee_account_labels.is_empty() {
                        "selected accounts".to_string()
                    } else {
                        missing_fee_account_labels.join(", ")
                    }
                )
            });
        }

        let fee_summary = if !resolved_accounts.is_empty() || req.include_fees {
            let net_cash_delta = if is_trim {
                clean_zero(gross_cash - total_fee_rep)
            } else {
                clean_zero(-(gross_cash + total_fee_rep))
            };
            Some(SizingFeeSummary {
                currency: ccy.to_string(),
                gross_transfer_reporting: gross_cash,
                total_fee_reporting: total_fee_rep,
                net_cash_delta_reporting: net_cash_delta,
                opening_nav_reporting: nav_ccy_val,
                post_fee_nav_reporting: clean_zero(nav_ccy_val - total_fee_rep),
                fee_applied: apply_fees && total_fee_rep > 0.0,
                fee_schedule_complete: fee_schedule_complete_for_point,
                gross_only_preview,
                fee_note: fee_model_note.clone().unwrap_or_default(),
            })
        } else {
            None
        };
        let mut legs_reconciled = true;
        if !account_legs.is_empty() {
            if let Some(ref fs) = fee_summary {
                let legs_gross: f64 = account_legs.iter().map(|l| l.gross_value_reporting).sum();
                let legs_net: f64 = account_legs
                    .iter()
                    .map(|l| l.net_cash_delta_reporting)
                    .sum();
                let gross_gap = (legs_gross - fs.gross_transfer_reporting).abs();
                let net_gap = (legs_net - fs.net_cash_delta_reporting).abs();
                if gross_gap > 0.01 || net_gap > 0.01 {
                    legs_reconciled = false;
                    size_failed_reasons.push(if lang == "ja" {
                        format!(
                            "口座明細の合計（グロス {}・純キャッシュ {}）がサマリー（グロス {}・純キャッシュ {}）と整合しないため確定できません。",
                            format_money(legs_gross, ccy),
                            format_signed_money(legs_net, ccy),
                            format_money(fs.gross_transfer_reporting, ccy),
                            format_signed_money(fs.net_cash_delta_reporting, ccy)
                        )
                    } else {
                        format!(
                            "Per-account leg totals (gross {}, net cash {}) do not reconcile with portfolio summary (gross {}, net cash {}); blocked before confirmation.",
                            format_money(legs_gross, ccy),
                            format_signed_money(legs_net, ccy),
                            format_money(fs.gross_transfer_reporting, ccy),
                            format_signed_money(fs.net_cash_delta_reporting, ccy)
                        )
                    });
                }
            }
        }

        let fee_pct_of_nav = if nav_ccy_val > 0.0 {
            total_fee_rep / nav_ccy_val
        } else {
            0.0
        };

        // Evaluate EVERY active rule at full precision WITH explicit fee deducted ONCE per scenario!
        let mut col_status: IndexMap<usize, (&'static str, Option<f64>, Option<String>)> =
            IndexMap::new();
        for rt in &resolved_rules {
            for &ci in &rt.target_col_indices {
                let ev = &market_evidence[&ci];
                let (pass, margin, obs_for_msg) =
                    rt.outcome(ev, rt.eff_threshold, x_pct, total_fee_rep, fee_pct_of_nav);
                let m_disp =
                    format_threshold_margin_precise(Some(margin), &rt.rule.unit, ccy, lang);
                if !pass {
                    let gap = format_precise_abs_gap(margin.abs(), &rt.rule.unit, ccy, lang);
                    let obs = format_threshold_val(Some(obs_for_msg), &rt.rule.unit, ccy);
                    let lim = format_threshold_val(Some(rt.eff_threshold), &rt.rule.unit, ccy);
                    financial_failed_reasons.push(if lang == "ja" {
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
        let mut predicted_by_parent: IndexMap<String, f64> = IndexMap::new();
        for (&ci, ev) in &market_evidence {
            let d_rep = clean_zero(ev.slope_rep_per_pct_holding * x_pct - total_fee_rep);
            let d_pct = clean_zero(ev.slope_pct_per_pct_holding * x_pct - fee_pct_of_nav);
            predicted_by_parent.insert(ev.parent_run_id.clone(), d_rep);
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

        let meets_financial_limits =
            financial_failed_reasons.is_empty() && !has_missing_required_market;
        let size_is_tradable = in_phys && on_step_grid && account_reachable && funding_sufficient;
        if size_is_tradable && meets_financial_limits && !legs_reconciled {
            blocked_only_by_reconciliation.set(true);
        }
        let meets_size_constraints = size_is_tradable && legs_reconciled;
        let dp_work_aborted = account_dp.as_ref().is_some_and(|d| d.work_budget_exceeded);
        let feasible = meets_financial_limits
            && meets_size_constraints
            && !fees_missing_blocked
            && (gross_only_preview || !req.include_fees || fee_known_for_all_used_accounts);
        // Gross-only estimates, missing-fee cases, weight-only research overrides on quantity books,
        // and work-budget-aborted searches MUST NOT issue an after-fee confirmable offer!
        let confirmable = feasible
            && !gross_only_preview
            && !fees_missing_blocked
            && !req.weight_only_research
            && !dp_work_aborted
            && (!req.include_fees || fee_schedule_complete_for_point);

        let mut failed_reasons = Vec::new();
        failed_reasons.extend(size_failed_reasons);
        failed_reasons.extend(financial_failed_reasons);
        let blocked_reason = if !confirmable {
            if gross_only_preview {
                Some(if lang == "ja" {
                    "グロス推計プレビュー: 口座別の明示的手数料が欠落しているため、手数料控除後の実行確定は無効です。".to_string()
                } else {
                    "Gross-only estimate: explicit fees are missing, so after-fee confirmation is disabled.".to_string()
                })
            } else if req.weight_only_research && !resolved_accounts.is_empty() {
                Some(
                    "Weight-only research mode bypasses account locks and lot steps; switch to account-aware sizing to confirm."
                        .to_string(),
                )
            } else if !failed_reasons.is_empty() {
                Some(failed_reasons.join(" "))
            } else if has_missing_required_market {
                Some("Incomplete market coverage prevents confirmation.".to_string())
            } else {
                Some("Candidate does not satisfy all constraints.".to_string())
            }
        } else {
            None
        };

        let nearest_valid_displays: Vec<String> = nearest_valid_steps
            .iter()
            .map(|v| format_size_display_lang(*v, &unit, inc, ccy, lang))
            .collect();

        // Build exact proposed_weights for digest binding
        let mut proposed_w = base_sample.holdings_weights.clone();
        if new_tk_w <= 1e-8 {
            proposed_w.shift_remove(&ticker);
        } else {
            proposed_w.insert(ticker.clone(), new_tk_w);
        }
        if new_cash_w > 1e-8 {
            proposed_w.insert(proceeds_ticker.clone(), new_cash_w);
        } else {
            proposed_w.shift_remove(&proceeds_ticker);
        }
        let parent_ids: Vec<String> = market_evidence
            .values()
            .map(|ev| ev.parent_run_id.clone())
            .collect();
        let acct_plan_digest = compute_account_plan_digest(
            &ticker,
            &proceeds_ticker,
            &direction,
            Some(exact_frac),
            ccy,
            &account_legs,
            fee_summary.as_ref(),
            use_account_dp && fee_schedule_complete_for_point && !gross_only_preview,
        );
        let (pv_id, pv_digest) = compute_preview_id_and_digest(
            comparison_id,
            &ticker,
            &proceeds_ticker,
            &direction,
            &unit,
            size_u,
            exact_frac,
            ccy,
            &proposed_w,
            &acct_plan_digest,
            &parent_ids,
            &predicted_by_parent,
        );

        let size_disp = if !on_step_grid {
            format_size_display_precise(size_u, &unit, inc, ccy, lang)
        } else {
            format_size_display_lang(size_u, &unit, inc, ccy, lang)
        };

        // Compute objective score on actual net outcomes!
        let selloff_min_net = per_market_effects
            .iter()
            .filter(|e| e.market_regime == "loss")
            .filter_map(|e| e.delta_reporting)
            .fold(f64::INFINITY, f64::min);
        let rebound_max_cost = per_market_effects
            .iter()
            .filter(|e| e.market_regime == "gain")
            .filter_map(|e| e.delta_reporting.map(|d| (-d).max(0.0)))
            .fold(0.0_f64, f64::max);
        let objective_score = match objective.as_str() {
            "max_selloff_protection" => {
                if selloff_min_net.is_finite() {
                    Some(selloff_min_net)
                } else {
                    per_market_effects
                        .iter()
                        .filter_map(|e| e.delta_reporting)
                        .reduce(f64::min)
                }
            }
            "min_rebound_cost" => Some(-rebound_max_cost),
            "largest_change" => Some(size_u),
            _ => Some(-size_u),
        };

        SizingCandidatePoint {
            size_value: size_u,
            size_unit: unit.clone(),
            size_display: size_disp,
            label,
            feasible,
            new_ticker_weight_pct: clean_zero(new_tk_w * 100.0),
            new_proceeds_weight_pct: clean_zero(new_cash_w * 100.0),
            per_market_effects,
            failed_reasons,
            verification_basis: if req.weight_only_research && !resolved_accounts.is_empty() {
                "weight_only_research".to_string()
            } else {
                "pinned_additive_verified".to_string()
            },
            exact_holding_fraction: Some(exact_frac),
            converted_pct_of_holding: Some(converted_pct),
            converted_weight_pp: Some(converted_pp),
            converted_gross_cash_reporting: Some(gross_cash),
            converted_net_cash_reporting: Some(if is_trim {
                clean_zero(gross_cash - total_fee_rep)
            } else {
                clean_zero(-(gross_cash + total_fee_rep))
            }),
            converted_shares: shares_cand_opt,
            converted_lots: lots_cand_opt,
            starting_shares: total_shares_opt,
            ending_shares: ending_shares_opt,
            opening_cash_weight_pct: Some(clean_zero(base_cash_w * 100.0)),
            meets_financial_limits,
            meets_size_constraints,
            on_step_grid,
            nearest_valid_steps,
            nearest_valid_displays,
            account_legs,
            fee_summary,
            tied_account_splits,
            confirmable,
            blocked_reason,
            preview_id: Some(pv_id),
            preview_digest: Some(pv_digest),
            fee_known_for_all_used_accounts,
            objective_score,
        }
    };

    // 6. Solve discrete feasible set — either exact bounded multi-account DP or exact closed-form grid!
    let cont_feasible = !unconditionally_infeasible && cont_lo_x <= cont_hi_x + 1e-12;
    let mut all_feasible_sizes_full: Vec<f64> = Vec::new();
    let mut feasible_sizes: Vec<f64> = Vec::new();
    let mut disconnected_intervals: Vec<SizingInterval> = Vec::new();
    let mut disc_lo_u: Option<f64> = None;
    let mut disc_hi_u: Option<f64> = None;
    let mut search_coverage = "exact_closed_form".to_string();
    let mut search_bound_note: Option<String> = None;
    let work_steps_evaluated = account_dp.as_ref().map(|d| d.work_steps_evaluated);

    if let Some(ref dp) = account_dp {
        search_coverage = if dp.work_budget_exceeded {
            search_bound_note = Some(format!(
                "Account DP search reached its safety work budget of {MAX_DP_TRANSITIONS} transitions; results are incomplete and unproved."
            ));
            "bounded_incomplete".to_string()
        } else if dp.bounded_incomplete {
            search_bound_note = Some(format!(
                "Account DP search reached its safety cap of {MAX_DP_STATES} discrete states; feasibility beyond the cap was not exhaustively proved."
            ));
            "bounded_incomplete".to_string()
        } else {
            "complete_bounded_dp".to_string()
        };
        if !has_missing_required_market && !fees_missing_blocked && !dp.work_budget_exceeded {
            for (k, slot) in dp.table.iter().enumerate() {
                if slot.is_none() {
                    continue;
                }
                let sh = clean_zero((k as f64) * dp.quantum);
                let size_u = shares_to_unit(sh);
                if enforce_unit_step_grid && !is_on_step_grid(size_u, inc) {
                    continue;
                }
                let pt = eval_candidate(size_u, "dp_check".to_string(), true);
                if pt.feasible {
                    all_feasible_sizes_full.push(clean_zero(size_u));
                }
            }
            if !all_feasible_sizes_full.is_empty() {
                disc_lo_u = all_feasible_sizes_full.first().copied();
                disc_hi_u = all_feasible_sizes_full.last().copied();
                let group_step = match unit.as_str() {
                    "lots" => inc,
                    "shares" => dp.quantum.max(inc),
                    _ => shares_to_unit(dp.quantum).max(inc),
                };
                disconnected_intervals = group_disconnected_intervals(
                    &all_feasible_sizes_full,
                    group_step,
                    &unit,
                    ccy,
                    lang,
                );
                if all_feasible_sizes_full.len() <= MAX_ENUMERATED_SIZES {
                    feasible_sizes = all_feasible_sizes_full.clone();
                } else {
                    feasible_sizes = all_feasible_sizes_full
                        .iter()
                        .take(MAX_ENUMERATED_SIZES)
                        .copied()
                        .collect();
                }
            }
        }
    } else if !fees_missing_blocked {
        let mut lo_opt = if cont_feasible {
            Some(snap_increment(
                cont_lo_u.max(phys_lo_x * unit_per_pct_holding),
                inc,
                true,
            ))
        } else {
            None
        };
        let mut hi_opt = if cont_feasible {
            Some(snap_increment(
                cont_hi_u.min(phys_hi_x * unit_per_pct_holding),
                inc,
                false,
            ))
        } else {
            None
        };
        if let (Some(mut lo), Some(mut hi)) = (lo_opt, hi_opt) {
            if !has_missing_required_market {
                while lo <= hi + 1e-12
                    && !eval_candidate(lo, "lower_check".to_string(), true).feasible
                {
                    lo = snap_increment(lo + inc, inc, true);
                }
                while hi >= lo - 1e-12
                    && !eval_candidate(hi, "upper_check".to_string(), true).feasible
                {
                    hi = snap_increment(hi - inc, inc, false);
                }
            }
            if lo <= hi + 1e-12 {
                lo_opt = Some(lo);
                hi_opt = Some(hi);
                let steps_total = (((hi - lo) / inc).round() as usize) + 1;
                if steps_total <= MAX_ENUMERATED_SIZES {
                    for s in 0..steps_total {
                        let v = snap_increment(lo + (s as f64) * inc, inc, false);
                        if v <= hi + 1e-9 {
                            feasible_sizes.push(v);
                        }
                    }
                    all_feasible_sizes_full = feasible_sizes.clone();
                } else {
                    all_feasible_sizes_full = vec![lo, hi];
                }
                disconnected_intervals = vec![SizingInterval {
                    continuous_min: cont_lo_u,
                    continuous_max: cont_hi_u,
                    discrete_min: Some(lo),
                    discrete_max: Some(hi),
                    discrete_count: Some(steps_total),
                    label: Some(if (lo - hi).abs() < 1e-9 {
                        format_size_display_lang(lo, &unit, inc, ccy, lang)
                    } else {
                        format!(
                            "{}–{}",
                            format_size_display_lang(lo, &unit, inc, ccy, lang),
                            format_size_display_lang(hi, &unit, inc, ccy, lang)
                        )
                    }),
                }];
            } else {
                lo_opt = None;
                hi_opt = None;
            }
        }
        disc_lo_u = lo_opt;
        disc_hi_u = hi_opt;
    }

    let is_discrete_feasible =
        disc_lo_u.is_some() && disc_hi_u.is_some() && !has_missing_required_market;
    let dp_incomplete = account_dp.as_ref().is_some_and(|d| d.bounded_incomplete);
    let dp_work_aborted = account_dp.as_ref().is_some_and(|d| d.work_budget_exceeded);

    let marks_unreconciled = !is_discrete_feasible && blocked_only_by_reconciliation.get();

    let (status, proof_status) = if fees_missing_blocked {
        ("incomplete", "missing_data")
    } else if gross_only_preview {
        if has_missing_required_market && !cont_feasible {
            ("infeasible", "proved_infeasible")
        } else if is_discrete_feasible {
            ("incomplete", "gross_only_estimate")
        } else if has_missing_required_market {
            ("incomplete", "missing_data")
        } else {
            ("infeasible", "proved_infeasible")
        }
    } else if dp_work_aborted {
        ("incomplete", "incomplete_search")
    } else if has_missing_required_market {
        if !cont_feasible {
            ("infeasible", "proved_infeasible")
        } else {
            ("incomplete", "missing_data")
        }
    } else if is_discrete_feasible {
        if dp_incomplete {
            ("feasible", "incomplete_search")
        } else {
            ("feasible", "verified_pass")
        }
    } else if dp_incomplete {
        ("incomplete", "incomplete_search")
    } else if marks_unreconciled {
        ("incomplete", "missing_data")
    } else {
        ("infeasible", "proved_infeasible")
    };

    let data_completeness = if fees_missing_blocked {
        "missing_fees".to_string()
    } else if gross_only_preview {
        "gross_only_estimate".to_string()
    } else if has_missing_required_market {
        "missing_market".to_string()
    } else if marks_unreconciled {
        "mark_mismatch".to_string()
    } else {
        "complete".to_string()
    };
    let account_feasibility = if !use_account_dp {
        "not_applicable".to_string()
    } else if fees_missing_blocked {
        if any_fee_known {
            "partial_unknown_fees".to_string()
        } else {
            "infeasible".to_string()
        }
    } else if is_discrete_feasible {
        "feasible".to_string()
    } else {
        "infeasible".to_string()
    };

    if fees_missing_blocked {
        let missing_lbl = if missing_fee_account_labels.is_empty() {
            "all accounts".to_string()
        } else {
            missing_fee_account_labels.join(", ")
        };
        missing_market_reasons.push(format!("Missing explicit fee schedule for {missing_lbl}"));
    } else if gross_only_preview {
        missing_market_reasons.push(
            "Gross-only estimate (explicit fee schedule missing; after-fee confirmation disabled)"
                .to_string(),
        );
    } else if marks_unreconciled {
        missing_market_reasons.push(format!(
            "Share marks for {ticker} that add up to its portfolio value"
        ));
    }

    let current_example_u = ref_size_pct * unit_per_pct_holding;
    let current_example_point = eval_candidate(
        current_example_u,
        if lang == "ja" {
            "現在の比較例".to_string()
        } else {
            "Current example".to_string()
        },
        false,
    );
    let current_example_feasible = Some(current_example_point.feasible);

    // Choose recommended point by scoring ACTUAL net outcomes across all feasible candidates!
    let mut non_monotonic_note: Option<String> = None;
    let recommended_point = if is_discrete_feasible {
        let eval_pts: Vec<SizingCandidatePoint> = all_feasible_sizes_full
            .iter()
            .map(|&sz| eval_candidate(sz, "obj_eval".to_string(), true))
            .collect();

        // Detect non-monotonic net protection jumps (where a larger feasible size protects LESS
        // due to an explicit fee step or discrete account jump!).
        let selloff_min = |pt: &SizingCandidatePoint| -> Option<f64> {
            let mut m = f64::INFINITY;
            for e in &pt.per_market_effects {
                if e.market_regime == "loss" {
                    if let Some(d) = e.delta_reporting {
                        m = m.min(d);
                    }
                }
            }
            m.is_finite().then_some(m)
        };
        for pair in eval_pts.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if let (Some(pa), Some(pb)) = (selloff_min(a), selloff_min(b)) {
                if pb < pa - 1e-6 {
                    let fa = a
                        .fee_summary
                        .as_ref()
                        .map(|f| f.total_fee_reporting)
                        .unwrap_or(0.0);
                    let fb = b
                        .fee_summary
                        .as_ref()
                        .map(|f| f.total_fee_reporting)
                        .unwrap_or(0.0);
                    non_monotonic_note = Some(if lang == "ja" {
                        format!(
                            "より大きいサイズ（{}）は手数料増加（{} → {}）により下落時の純保護額が低下します（{} の {} に対し {} は {}）。",
                            b.size_display,
                            format_money(fa, ccy),
                            format_money(fb, ccy),
                            a.size_display,
                            format_signed_money(pa, ccy),
                            b.size_display,
                            format_signed_money(pb, ccy)
                        )
                    } else {
                        format!(
                            "Larger change ({}) protects less after fees because explicit fees jump from {} to {} ({} net worst-sell-off protection at {} vs {} at {}).",
                            b.size_display,
                            format_money(fa, ccy),
                            format_money(fb, ccy),
                            format_signed_money(pa, ccy),
                            a.size_display,
                            format_signed_money(pb, ccy),
                            b.size_display
                        )
                    });
                    break;
                }
            }
        }

        let chosen_u = match objective.as_str() {
            "largest_change" => disc_hi_u.unwrap_or(0.0),
            "max_selloff_protection" => {
                let best = eval_pts.iter().max_by(|a, b| {
                    let sa = selloff_min(a).unwrap_or(f64::NEG_INFINITY);
                    let sb = selloff_min(b).unwrap_or(f64::NEG_INFINITY);
                    let sum_a: f64 = a
                        .per_market_effects
                        .iter()
                        .filter(|e| e.market_regime == "loss")
                        .filter_map(|e| e.delta_reporting)
                        .sum();
                    let sum_b: f64 = b
                        .per_market_effects
                        .iter()
                        .filter(|e| e.market_regime == "loss")
                        .filter_map(|e| e.delta_reporting)
                        .sum();
                    let reb_a: f64 = a
                        .per_market_effects
                        .iter()
                        .filter(|e| e.market_regime == "gain")
                        .filter_map(|e| e.delta_reporting)
                        .sum();
                    let reb_b: f64 = b
                        .per_market_effects
                        .iter()
                        .filter(|e| e.market_regime == "gain")
                        .filter_map(|e| e.delta_reporting)
                        .sum();
                    if (sa - sb).abs() > 1e-9 {
                        sa.total_cmp(&sb)
                    } else if (sum_a - sum_b).abs() > 1e-9 {
                        sum_a.total_cmp(&sum_b)
                    } else if (reb_a - reb_b).abs() > 1e-9 {
                        reb_a.total_cmp(&reb_b)
                    } else {
                        b.size_value.total_cmp(&a.size_value)
                    }
                });
                best.map(|p| p.size_value)
                    .unwrap_or(disc_hi_u.unwrap_or(0.0))
            }
            "min_rebound_cost" => {
                let reb_cost = |pt: &SizingCandidatePoint| -> f64 {
                    pt.per_market_effects
                        .iter()
                        .filter(|e| e.market_regime == "gain")
                        .filter_map(|e| e.delta_reporting.map(|d| (-d).max(0.0)))
                        .fold(0.0_f64, f64::max)
                };
                let best = eval_pts.iter().min_by(|a, b| {
                    let ca = reb_cost(a);
                    let cb = reb_cost(b);
                    if (ca - cb).abs() > 1e-9 {
                        ca.total_cmp(&cb)
                    } else {
                        let sa = selloff_min(a).unwrap_or(f64::NEG_INFINITY);
                        let sb = selloff_min(b).unwrap_or(f64::NEG_INFINITY);
                        if (sa - sb).abs() > 1e-9 {
                            sb.total_cmp(&sa)
                        } else {
                            a.size_value.total_cmp(&b.size_value)
                        }
                    }
                });
                best.map(|p| p.size_value)
                    .unwrap_or(disc_lo_u.unwrap_or(0.0))
            }
            _ => disc_lo_u.unwrap_or(0.0),
        };
        let lbl = match (objective.as_str(), lang == "ja") {
            ("max_selloff_protection", true) => "手数料後の保護最大サイズ",
            ("max_selloff_protection", false) => "Best after-fee protection",
            ("min_rebound_cost", true) => "反発コスト最小サイズ",
            ("min_rebound_cost", false) => "Lowest rebound cost",
            ("largest_change", true) => "最大適合サイズ",
            ("largest_change", false) => "Largest feasible size",
            (_, true) => "最小適合サイズ",
            (_, false) => "Smallest feasible size",
        };
        Some(eval_candidate(chosen_u, lbl.to_string(), true))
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
                true,
            )
        })
    } else {
        None
    };

    // Explicit manual preview: ALWAYS enforce step grid & account reachability!
    let selected_preview = req.preview_size.filter(|v| v.is_finite()).map(|pv| {
        let disp = format_size_display_precise(pv, &unit, inc, ccy, lang);
        eval_candidate(
            pv,
            if lang == "ja" {
                format!("プレビュー（{disp}）")
            } else {
                format!("Preview ({disp})")
            },
            true,
        )
    });

    // Side-by-side explicit neighbor comparisons (e.g., "Show 28, 29 and 30 side by side")
    let mut neighbor_comparisons: Vec<SizingCandidatePoint> = Vec::new();
    for &cmp_sz in &req.compare_sizes {
        if cmp_sz.is_finite() && cmp_sz >= 0.0 {
            let disp = format_size_display_lang(cmp_sz, &unit, inc, ccy, lang);
            neighbor_comparisons.push(eval_candidate(cmp_sz, disp, true));
        }
    }
    // Also populate automatic reachable neighbors around selected/recommended size on quantity books
    // (in ANY unit — shares, lots, cash, pct_of_holding, weight_pp — ALWAYS labeled in active unit!)
    if neighbor_comparisons.is_empty() {
        if let Some(ref dp) = account_dp {
            if let Some(center_pt) = selected_preview.as_ref().or(recommended_point.as_ref()) {
                let mut cand_sizes_u: Vec<f64> = Vec::new();
                if !center_pt.meets_size_constraints && !center_pt.nearest_valid_steps.is_empty() {
                    for &nv in &center_pt.nearest_valid_steps {
                        cand_sizes_u.push(nv);
                    }
                } else if let Some(center_sh) = center_pt.converted_shares {
                    let near_sh = dp.nearest_reachable_shares(center_sh);
                    if let Some(&b_sh) = near_sh.iter().find(|&&s| s < center_sh - 1e-9) {
                        cand_sizes_u.push(shares_to_unit(b_sh));
                    } else if matches!(unit.as_str(), "shares" | "lots")
                        && center_pt.size_value - inc >= 0.0
                    {
                        cand_sizes_u.push(clean_zero(center_pt.size_value - inc));
                    }
                    cand_sizes_u.push(center_pt.size_value);
                    if let Some(&a_sh) = near_sh.iter().find(|&&s| s > center_sh + 1e-9) {
                        cand_sizes_u.push(shares_to_unit(a_sh));
                    } else if matches!(unit.as_str(), "shares" | "lots")
                        && center_pt.size_value + inc <= phys_hi_x * unit_per_pct_holding + inc
                    {
                        cand_sizes_u.push(clean_zero(center_pt.size_value + inc));
                    }
                }
                cand_sizes_u.sort_by(|a, b| a.total_cmp(b));
                cand_sizes_u.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
                for cand in cand_sizes_u {
                    if cand >= 0.0 {
                        let disp = format_size_display_lang(cand, &unit, inc, ccy, lang);
                        neighbor_comparisons.push(eval_candidate(cand, disp, true));
                    }
                }
            }
        } else if matches!(unit.as_str(), "shares" | "lots") {
            if let Some(center) = selected_preview
                .as_ref()
                .or(recommended_point.as_ref())
                .map(|p| p.size_value)
            {
                let step_n = inc;
                for cand in [center - step_n, center, center + step_n] {
                    if cand >= 0.0 && cand <= phys_hi_x * unit_per_pct_holding + step_n {
                        let disp = format_size_display_lang(cand, &unit, inc, ccy, lang);
                        neighbor_comparisons.push(eval_candidate(cand, disp, true));
                    }
                }
            }
        }
    }

    // Combined multi-part lot check when user asked BOTH "Show 28, 29 and 30 side by side" AND
    // "What if only ten-share lots are allowed?"
    let mut lot_restriction_note: Option<String> = None;
    if unit == "shares" && !req.compare_sizes.is_empty() {
        if let Some(ls) = req.lot_size.filter(|v| v.is_finite() && *v > 1.0) {
            let mut lot_req = req.clone();
            lot_req.size_unit = "lots".to_string();
            lot_req.increment = Some(1.0);
            lot_req.compare_sizes.clear();
            lot_req.preview_size = None;
            let lot_res = compute_feasible_position_size(
                runs,
                matrix,
                active_rules,
                &lot_req,
                comparison_id,
                ccy,
                lang,
            );
            let note = if lot_res.status == "feasible" {
                let lo_l = lot_res.discrete_min.unwrap_or(0.0);
                let hi_l = lot_res.discrete_max.unwrap_or(lo_l);
                if lang == "ja" {
                    format!(
                        "{ls:.0}株単元制限を課す場合: {:.0}〜{:.0}単元（{:.0}〜{:.0}株）が適合します。",
                        lo_l,
                        hi_l,
                        lo_l * ls,
                        hi_l * ls
                    )
                } else if (lo_l - hi_l).abs() < 1e-9 {
                    format!(
                        "Under a {ls:.0}-share lot restriction: only {lo_l:.0} lots ({:.0} shares) fits.",
                        lo_l * ls
                    )
                } else {
                    format!(
                        "Under a {ls:.0}-share lot restriction: {lo_l:.0}–{hi_l:.0} lots ({:.0}–{:.0} shares) fit.",
                        lo_l * ls,
                        hi_l * ls
                    )
                }
            } else if lang == "ja" {
                format!(
                    "{ls:.0}株単元制限を課す場合: 適合する単元サイズはありません（条件は自動緩和していません）。"
                )
            } else {
                format!(
                    "Under a {ls:.0}-share lot restriction: no lot size meets all active limits simultaneously (no solution)."
                )
            };
            warnings.push(note.clone());
            lot_restriction_note = Some(note);
        }
    }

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
                        format_size_display_lang(below, &unit, inc, ccy, lang)
                    )
                } else {
                    format!(
                        "Adjacent excluded below ({})",
                        format_size_display_lang(below, &unit, inc, ccy, lang)
                    )
                },
                true,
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
                        format_size_display_lang(above, &unit, inc, ccy, lang)
                    )
                } else {
                    format!(
                        "Adjacent excluded above ({})",
                        format_size_display_lang(above, &unit, inc, ccy, lang)
                    )
                },
                true,
            );
            if !pt.feasible {
                adjacent_excluded.push(pt);
            }
        }
    }

    // 7. When INFEASIBLE, compute smallest single-limit relaxation suggestions (informational only!)
    //    On DP-backed books, check ONLY reachable account share counts so we never suggest an
    //    impossible share count with fabricated 0.0 fee!
    let mut relaxation_suggestions: Vec<SizingRelaxationSuggestion> = Vec::new();
    if status == "infeasible" && !unconditionally_infeasible {
        // At a given size, does every rule except the one to relax pass after fees?
        let others_pass = |relaxed: &ResolvedRuleTarget, size_u: f64, fee: f64| {
            let x_pct = size_u / unit_per_pct_holding;
            let fee_pct = if nav_ccy_val > 0.0 {
                fee / nav_ccy_val
            } else {
                0.0
            };
            resolved_rules
                .iter()
                .filter(|rt| !std::ptr::eq(*rt, relaxed))
                .all(|rt| {
                    rt.target_col_indices.iter().all(|ci| {
                        rt.outcome(&market_evidence[ci], rt.eff_threshold, x_pct, fee, fee_pct)
                            .0
                    })
                })
        };
        // Reachable sizes with their fee, smallest first. Without account data the bound itself is
        // the only candidate.
        let reachable: Option<Vec<(f64, f64)>> = account_dp.as_ref().map(|dp| {
            dp.table
                .iter()
                .enumerate()
                .filter_map(|(k, slot)| {
                    let size_u = shares_to_unit((k as f64) * dp.quantum);
                    let fee = if apply_fees {
                        slot.as_ref()?.total_fee
                    } else {
                        slot.as_ref().map(|_| 0.0)?
                    };
                    (!enforce_unit_step_grid || is_on_step_grid(size_u, inc))
                        .then_some((size_u, fee))
                })
                .collect()
        });
        let smallest_u = snap_increment(cont_lo_u.max(phys_lo_x * unit_per_pct_holding), inc, true);
        let largest_u = snap_increment(cont_hi_u.min(phys_hi_x * unit_per_pct_holding), inc, false);
        for relaxes_cap in [true, false] {
            for rt in &resolved_rules {
                let relaxable = match rt.rule.kind.as_str() {
                    "max_upside_cost" | "max_drag_vs_baseline" => relaxes_cap,
                    "min_savings" | "min_delta_vs_baseline" => !relaxes_cap,
                    _ => false,
                };
                if !relaxable {
                    continue;
                }
                // The smallest size that meets the floors when a cap is raised, the largest one
                // that meets the caps when a floor is lowered.
                let fits = |&(size_u, fee): &(f64, f64)| {
                    let in_range = if relaxes_cap {
                        size_u + 1e-9 >= smallest_u
                    } else {
                        size_u - 1e-9 <= largest_u
                    };
                    size_u > 1e-9 && in_range && others_pass(rt, size_u, fee)
                };
                let found = match &reachable {
                    Some(sizes) if relaxes_cap => sizes.iter().copied().find(fits),
                    Some(sizes) => sizes.iter().rev().copied().find(fits),
                    None => {
                        Some((if relaxes_cap { smallest_u } else { largest_u }, 0.0)).filter(fits)
                    }
                };
                let Some((size_u, fee)) = found else {
                    continue;
                };
                if !eval_candidate(size_u, "relaxation".to_string(), true).meets_size_constraints {
                    continue;
                }
                let x_pct = size_u / unit_per_pct_holding;
                let fee_pct = if nav_ccy_val > 0.0 {
                    fee / nav_ccy_val
                } else {
                    0.0
                };
                let worst = rt
                    .target_col_indices
                    .iter()
                    .filter_map(|ci| {
                        let ev = &market_evidence[ci];
                        let (pass, margin, observed) =
                            rt.outcome(ev, rt.eff_threshold, x_pct, fee, fee_pct);
                        (!pass).then_some((margin, observed, &ev.col_label))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                let Some((_, observed, market_label)) = worst else {
                    continue;
                };
                if observed < 0.0 {
                    continue;
                }
                let suggested_val =
                    round_limit_for_pass(observed, relaxes_cap, &rt.rule.unit, ccy).max(0.0);
                let delta_val = clean_zero(suggested_val - rt.eff_threshold);
                let sz_disp = format_size_display_lang(size_u, &unit, inc, ccy, lang);
                let cur_disp = format_threshold_val(Some(rt.eff_threshold), &rt.rule.unit, ccy);
                let sug_disp = format_threshold_val(Some(suggested_val), &rt.rule.unit, ccy);
                let del_disp =
                    format_threshold_margin_precise(Some(delta_val), &rt.rule.unit, ccy, lang);
                let exact_note = if rt.rule.unit == "reporting_money" {
                    format_money_4dp(observed, ccy)
                } else {
                    format!("{observed:.4}")
                };
                let explanation = match (relaxes_cap, lang == "ja") {
                    (true, true) => format!(
                        "下落時の条件を維持する場合、{sz_disp} で反発時の上限を {cur_disp} から {sug_disp} 以上（{del_disp}、実測 {exact_note}）へ引き上げると適合します（自動適用していません）。"
                    ),
                    (true, false) => format!(
                        "Holding the protection floor fixed, raising '{}' from {cur_disp} to at least {sug_disp} ({del_disp}; exact {exact_note} at {sz_disp}) restores feasibility at {sz_disp} (not applied automatically).",
                        rt.rule.label
                    ),
                    (false, true) => format!(
                        "反発時の上限を維持する場合、{sz_disp} で下落時の下限を {cur_disp} から {sug_disp} 以下（{del_disp}、実測 {exact_note}）へ引き下げると適合します（自動適用していません）。"
                    ),
                    (false, false) => format!(
                        "Holding the rebound cap fixed, lowering '{}' from {cur_disp} to at most {sug_disp} ({del_disp}; exact {exact_note} at {sz_disp}) restores feasibility at {sz_disp} (not applied automatically).",
                        rt.rule.label
                    ),
                };
                relaxation_suggestions.push(SizingRelaxationSuggestion {
                    rule_id: rt.rule.rule_id.clone(),
                    rule_label: rt.rule.label.clone(),
                    market_label: market_label.clone(),
                    current_limit_value: rt.eff_threshold,
                    current_limit_display: cur_disp,
                    suggested_limit_value: suggested_val,
                    suggested_limit_display: sug_disp,
                    delta_value: delta_val,
                    delta_display: del_disp,
                    resulting_size_value: size_u,
                    resulting_size_display: sz_disp,
                    explanation,
                });
            }
        }
    }

    // 8. Build explicit server-validated confirmation offer ONLY when the active candidate is
    //    STRICTLY confirmable! (Blocker C: an off-step or infeasible preview MUST yield None!)
    let active_candidate = if selected_preview.is_some() {
        selected_preview.as_ref()
    } else {
        recommended_point.as_ref()
    };
    let multi_market_test_offer = active_candidate.filter(|pt| pt.confirmable).map(|pt| {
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
        } else {
            proposed.shift_remove(&proceeds_ticker);
        }
        let dir_word = if is_trim { "Trim" } else { "Add" };
        let child_plans: Vec<MultiMarketChildPlan> = market_evidence
            .values()
            .map(|ev| MultiMarketChildPlan {
                market_col_key: ev.col_key.clone(),
                market_label: ev.col_label.clone(),
                parent_run_id: ev.parent_run_id.clone(),
                parent_label: ev.parent_label.clone(),
                preserved_locks: ev.preserved_locks.clone(),
                effective_date: ev.effective_date.clone(),
                branch_label: format!("{dir_word} {ticker} {} · {}", pt.size_display, ev.col_label),
            })
            .collect();
        let mut predicted_map: IndexMap<String, f64> = IndexMap::new();
        for (ev, eff) in market_evidence.values().zip(pt.per_market_effects.iter()) {
            if let Some(d) = eff.delta_reporting {
                predicted_map.insert(ev.parent_run_id.clone(), d);
            }
        }
        let base_cash_pct = base_cash_w * 100.0;
        let fee_suffix = pt
            .fee_summary
            .as_ref()
            .filter(|f| f.total_fee_reporting > 0.0)
            .map(|f| {
                format!(
                    ", explicit fees {}, post-fee NAV {}",
                    format_money(f.total_fee_reporting, ccy),
                    format_money(f.post_fee_nav_reporting, ccy)
                )
            })
            .unwrap_or_default();
        let diff_summary = format!(
            "{ticker}: {:.3}% → {:.3}%, {proceeds_ticker}: {:.3}% → {:.3}%{fee_suffix}",
            w_base * 100.0,
            pt.new_ticker_weight_pct,
            base_cash_pct,
            pt.new_proceeds_weight_pct
        );
        let action_prompt = if lang == "ja" {
            format!(
                "{ticker} の {} {}案を全 {} 市場で実行して検証（元の比較を維持・$0）",
                pt.size_display,
                if is_trim { "削減" } else { "追加" },
                child_plans.len()
            )
        } else {
            format!(
                "Test {} {ticker} {} in all {} markets (keep original comparison intact, $0)",
                pt.size_display,
                if is_trim { "trim" } else { "add" },
                child_plans.len()
            )
        };
        let acct_plan_digest = compute_account_plan_digest(
            &ticker,
            &proceeds_ticker,
            &direction,
            pt.exact_holding_fraction,
            ccy,
            &pt.account_legs,
            pt.fee_summary.as_ref(),
            use_account_dp
                && pt
                    .fee_summary
                    .as_ref()
                    .map(|f| f.fee_schedule_complete && !f.gross_only_preview)
                    .unwrap_or(true),
        );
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
            preview_id: pt.preview_id.clone(),
            preview_digest: pt.preview_digest.clone(),
            confirmable: true,
            blocked_reason: None,
            settings_version: None,
            direction: Some(direction.clone()),
            exact_holding_fraction: pt.exact_holding_fraction,
            account_legs: pt.account_legs.clone(),
            fee_summary: pt.fee_summary.clone(),
            predicted_effects_by_parent: predicted_map,
            expires_at: None,
            currency: Some(ccy.to_string()),
            account_plan_digest: Some(acct_plan_digest),
        }
    });

    let active_preview_id = active_candidate.and_then(|pt| pt.preview_id.clone());
    let active_preview_digest = active_candidate.and_then(|pt| pt.preview_digest.clone());
    let result_confirmable = multi_market_test_offer.is_some();

    // Echo normalized request so UI/widget/language/currency switches preserve active account/fee settings!
    let mut echoed_req = req.clone();
    echoed_req.ticker = Some(ticker.clone());
    echoed_req.proceeds_ticker = Some(proceeds_ticker.clone());
    echoed_req.size_unit = unit.clone();
    echoed_req.objective = objective.clone();
    echoed_req.direction = Some(direction.clone());
    if unit == "cash" && echoed_req.size_currency.is_none() {
        echoed_req.size_currency = Some(ccy.to_string());
    }

    // 9. Build exact unit-aware EN/JA headline & detailed Markdown summary
    let intervals = if !disconnected_intervals.is_empty() {
        disconnected_intervals.clone()
    } else if cont_feasible {
        vec![SizingInterval {
            continuous_min: cont_lo_u,
            continuous_max: cont_hi_u,
            discrete_min: disc_lo_u,
            discrete_max: disc_hi_u,
            discrete_count: None,
            label: None,
        }]
    } else {
        Vec::new()
    };

    let (headline, summary_markdown) = build_sizing_markdown(
        status,
        &objective,
        &ticker,
        &proceeds_ticker,
        &unit,
        inc,
        ref_size_pct * unit_per_pct_holding,
        current_example_point.feasible,
        cont_feasible.then_some((cont_lo_u, cont_hi_u)),
        disc_lo_u.zip(disc_hi_u),
        &disconnected_intervals,
        lower_binding_constraint.as_ref(),
        upper_binding_constraint.as_ref(),
        recommended_point.as_ref(),
        selected_preview.as_ref(),
        &adjacent_excluded,
        &neighbor_comparisons,
        &relaxation_suggestions,
        &all_bounds,
        &missing_market_reasons,
        lot_restriction_note.as_deref(),
        non_monotonic_note.as_deref(),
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
        direction,
        lot_size: req.lot_size,
        current_example_size: Some(current_example_u),
        current_example_feasible,
        continuous_min: cont_feasible.then_some(cont_lo_u),
        continuous_max: cont_feasible.then_some(cont_hi_u),
        discrete_min: disc_lo_u,
        discrete_max: disc_hi_u,
        intervals,
        feasible_sizes,
        disconnected_intervals,
        lower_binding_constraint,
        upper_binding_constraint,
        all_bounds,
        recommended_point,
        upper_boundary_point,
        current_example_point: Some(current_example_point),
        selected_preview,
        adjacent_excluded,
        neighbor_comparisons,
        relaxation_suggestions,
        preconditions: PositionSizingPreconditionCheck {
            passed: true,
            method: if req.weight_only_research && !resolved_accounts.is_empty() {
                "weight_only_research".to_string()
            } else {
                "pinned_additive_verified".to_string()
            },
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
        verification_basis: if req.weight_only_research && !resolved_accounts.is_empty() {
            "weight_only_research".to_string()
        } else {
            "pinned_additive_verified".to_string()
        },
        search_coverage,
        search_bound_note,
        proof_status: proof_status.to_string(),
        fee_model_note,
        opening_cash_weight_pct: Some(clean_zero(base_cash_w * 100.0)),
        reference_total_shares: total_shares_opt,
        unit_price_reporting: unit_price_opt,
        preview_id: active_preview_id,
        preview_digest: active_preview_digest,
        confirmable: result_confirmable,
        warnings,
        active_request: Some(Box::new(echoed_req)),
        non_monotonic_note,
        data_completeness,
        account_feasibility,
        work_steps_evaluated,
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
    objective: &str,
    ticker: &str,
    proceeds_ticker: &str,
    unit: &str,
    inc: f64,
    current_example_u: f64,
    current_feasible: bool,
    cont_range: Option<(f64, f64)>,
    disc_range: Option<(f64, f64)>,
    disconnected_intervals: &[SizingInterval],
    lower_bind: Option<&SizingConstraintBound>,
    upper_bind: Option<&SizingConstraintBound>,
    recommended: Option<&SizingCandidatePoint>,
    preview: Option<&SizingCandidatePoint>,
    adjacent_excluded: &[SizingCandidatePoint],
    neighbor_comparisons: &[SizingCandidatePoint],
    relaxations: &[SizingRelaxationSuggestion],
    all_bounds: &[SizingConstraintBound],
    missing_reasons: &[String],
    lot_restriction_note: Option<&str>,
    non_monotonic_note: Option<&str>,
    ccy: &str,
    lang: &str,
) -> (String, String) {
    // Blocker B fix: NEVER duplicate "pp pp" and NEVER append "%" to cash/shares/lots!
    let unit_suffix = match (unit, lang == "ja") {
        ("pct_of_holding", true) => format!("（{ticker} 保有量比）"),
        ("pct_of_holding", false) => format!(" of original {ticker} holding"),
        ("weight_pp", true) => "（ポートフォリオ構成比）".to_string(),
        ("weight_pp", false) => " of portfolio weight".to_string(),
        ("cash", true) => format!("（グロス金額・{ccy}）"),
        ("cash", false) => format!(" gross ({ccy})"),
        ("shares", _) => String::new(),
        ("lots", _) => String::new(),
        _ => String::new(),
    };
    let cur_disp = format_size_display_lang(current_example_u, unit, inc, ccy, lang);
    let rec_obj_title = match (objective, lang == "ja") {
        ("max_selloff_protection", true) => "手数料後の保護最大サイズ",
        ("max_selloff_protection", false) => "Best after-fee protection",
        ("min_rebound_cost", true) => "反発コスト最小サイズ",
        ("min_rebound_cost", false) => "Lowest rebound cost",
        ("largest_change", true) => "最大適合サイズ",
        ("largest_change", false) => "Largest feasible size",
        (_, true) => "最小適合サイズ",
        (_, false) => "Smallest feasible size",
    };

    let headline = match status {
        "feasible" => {
            let (dlo, dhi) = disc_range.unwrap_or((0.0, 0.0));
            let (clo, chi) = cont_range.unwrap_or((dlo, dhi));
            let rec_disp = recommended
                .map(|r| r.size_display.clone())
                .unwrap_or_else(|| format_size_display_lang(dlo, unit, inc, ccy, lang));
            let range_str = if disconnected_intervals.len() > 1 {
                disconnected_intervals
                    .iter()
                    .filter_map(|iv| iv.label.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            } else if (dlo - dhi).abs() < 1e-9 {
                format_size_display_lang(dlo, unit, inc, ccy, lang)
            } else {
                format!(
                    "{}–{}",
                    format_size_display_lang(dlo, unit, inc, ccy, lang),
                    format_size_display_lang(dhi, unit, inc, ccy, lang)
                )
            };
            let clo_s = format_continuous_size(clo, unit, ccy, lang);
            let chi_s = format_continuous_size(chi, unit, ccy, lang);
            let lo_mkt = lower_bind
                .map(|b| b.market_label.as_str())
                .unwrap_or("lower bound");
            let hi_mkt = upper_bind
                .map(|b| b.market_label.as_str())
                .unwrap_or("upper bound");
            let fee_part = recommended
                .and_then(|r| r.fee_summary.as_ref())
                .filter(|f| f.total_fee_reporting > 0.0)
                .map(|f| {
                    if lang == "ja" {
                        format!(
                            "・明示的手数料 {}",
                            format_money(f.total_fee_reporting, ccy)
                        )
                    } else {
                        format!(
                            ", explicit fees {}",
                            format_money(f.total_fee_reporting, ccy)
                        )
                    }
                })
                .unwrap_or_default();
            if lang == "ja" {
                format!(
                    "適合範囲: {range_str}{unit_suffix}（連続解 {clo_s}〜{chi_s}）。{rec_obj_title}: {rec_disp}{fee_part}（下限制約: {lo_mkt}、上限制約: {hi_mkt}）。"
                )
            } else {
                format!(
                    "Feasible range: {range_str}{unit_suffix} (continuous {clo_s}–{chi_s}). {rec_obj_title}: {rec_disp}{fee_part} (lower edge set by {lo_mkt}; upper edge set by {hi_mkt})."
                )
            }
        }
        "incomplete" => {
            if lang == "ja" {
                format!(
                    "対象市場またはデータが不足しているため適合範囲を確定できません（{}）。",
                    missing_reasons.join("・")
                )
            } else {
                format!(
                    "Incomplete coverage or data prevents certifying a feasible range ({}).",
                    missing_reasons.join("; ")
                )
            }
        }
        _ => {
            let lo_note = lower_bind
                .and_then(|b| {
                    b.continuous_size.map(|v| {
                        format!(
                            "{} ({})",
                            format_continuous_size(v, unit, ccy, lang),
                            b.market_label
                        )
                    })
                })
                .unwrap_or_else(|| "lower bound".to_string());
            let hi_note = upper_bind
                .and_then(|b| {
                    b.continuous_size.map(|v| {
                        format!(
                            "{} ({})",
                            format_continuous_size(v, unit, ccy, lang),
                            b.market_label
                        )
                    })
                })
                .unwrap_or_else(|| "upper bound".to_string());
            if lang == "ja" {
                format!(
                    "指定刻み幅・制約・手数料の下で全条件を満たすサイズはありません（連続下限 {lo_note}、連続上限 {hi_note}、条件は自動緩和していません）。"
                )
            } else {
                format!(
                    "No permitted size meets all active limits under the requested step, account, and fee constraints (continuous lower bound {lo_note}, upper bound {hi_note}; no limit relaxed automatically)."
                )
            }
        }
    };

    let mut md = format!("**{headline}**\n\n");
    if let Some(nm) = non_monotonic_note {
        md.push_str(&format!(
            "- **{}:** {nm}\n",
            if lang == "ja" {
                "手数料による逆転注意"
            } else {
                "Fee-jump trade-off"
            }
        ));
    }

    if let Some(pv) = preview {
        let effects_str: Vec<String> = pv
            .per_market_effects
            .iter()
            .map(|e| format!("{}: {}", e.market_label, e.delta_display))
            .collect();
        let status_tag = if pv.feasible {
            "PASS"
        } else if pv.meets_financial_limits && !pv.meets_size_constraints {
            if lang == "ja" {
                "FAIL（金額条件適合・刻み幅/口座制約不適合）"
            } else {
                "FAIL (meets financial limits, fails step/account constraint)"
            }
        } else {
            "FAIL"
        };
        md.push_str(&format!(
            "- **{}:** `{ticker}` {:.3}% / `{proceeds_ticker}` {:.3}% — {} (**{}**)\n",
            pv.label,
            pv.new_ticker_weight_pct,
            pv.new_proceeds_weight_pct,
            effects_str.join(" · "),
            status_tag
        ));
        if !pv.failed_reasons.is_empty() {
            md.push_str(&format!("  - {}\n", pv.failed_reasons.join(" ")));
        }
        if !pv.nearest_valid_displays.is_empty() {
            let near_line = if lang == "ja" {
                format!(
                    "  - 最寄りの有効ステップ: {}（自動選択なし）\n",
                    pv.nearest_valid_displays.join(", ")
                )
            } else {
                format!(
                    "  - Nearest valid grid steps: {} (neither auto-selected)\n",
                    pv.nearest_valid_displays.join(", ")
                )
            };
            md.push_str(&near_line);
        }
    }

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
        } else {
            md.push_str(&format!(
                "- **{} ({}):** `{ticker}` {:.3}% of NAV, `{proceeds_ticker}` {:.3}% of NAV — {} (pinned additive evidence, 0 new runs, $0).\n",
                rec.label,
                rec.size_display,
                rec.new_ticker_weight_pct,
                rec.new_proceeds_weight_pct,
                effects_str.join(" · ")
            ));
        }
        if !rec.account_legs.is_empty() {
            let legs_s: Vec<String> = rec
                .account_legs
                .iter()
                .map(|l| {
                    if l.used {
                        let sh_s = if (l.delta_shares - l.delta_shares.round()).abs() < 1e-6 {
                            format!("{:+.0}", l.delta_shares)
                        } else {
                            format!("{:+.2}", l.delta_shares)
                        };
                        format!(
                            "{}: {} sh (fee {})",
                            l.account_label,
                            sh_s,
                            format_money(l.explicit_fee_reporting, ccy)
                        )
                    } else {
                        format!(
                            "{}: 0 sh ({})",
                            l.account_label,
                            l.locked_reason.as_deref().unwrap_or("unused")
                        )
                    }
                })
                .collect();
            md.push_str(&format!(
                "- **{}:** {}\n",
                if lang == "ja" {
                    "口座内訳"
                } else {
                    "Account allocation"
                },
                legs_s.join(" · ")
            ));
        }
        if let Some(ref fs) = rec.fee_summary {
            if fs.total_fee_reporting > 0.0 || fs.gross_only_preview {
                md.push_str(&format!(
                    "- **{}:** gross {}, fees {}, net cash {}, post-fee NAV {}\n",
                    if lang == "ja" {
                        "手数料・キャッシュ明細"
                    } else {
                        "Fees & net cash"
                    },
                    format_money(fs.gross_transfer_reporting, ccy),
                    format_money(fs.total_fee_reporting, ccy),
                    format_signed_money(fs.net_cash_delta_reporting, ccy),
                    format_money(fs.post_fee_nav_reporting, ccy),
                ));
            }
        }
        md.push_str(&format!(
            "- **{} ({cur_disp}):** {}\n",
            if lang == "ja" {
                "現在の比較例"
            } else {
                "Current example"
            },
            if current_feasible {
                if lang == "ja" {
                    "条件適合"
                } else {
                    "meets all active limits"
                }
            } else if lang == "ja" {
                "条件未達"
            } else {
                "fails at least one active limit"
            }
        ));
    }

    if let Some(note) = lot_restriction_note {
        md.push_str(&format!("\n- **Lot check:** {note}\n"));
    }

    if !neighbor_comparisons.is_empty() {
        md.push_str(if lang == "ja" {
            "\n**候補サイズ比較:**\n"
        } else {
            "\n**Side-by-Side Size Comparison:**\n"
        });
        for nb in neighbor_comparisons {
            let effs: Vec<String> = nb
                .per_market_effects
                .iter()
                .map(|e| format!("{}: {}", e.market_label, e.delta_display))
                .collect();
            let reason_s = if nb.feasible {
                "PASS".to_string()
            } else {
                format!("FAIL — {}", nb.failed_reasons.join("; "))
            };
            md.push_str(&format!(
                "- **{}:** {} ({})\n",
                nb.size_display,
                effs.join(" · "),
                reason_s
            ));
        }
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

/// Outcome of exact bounded multi-account share-supply reachability check.
#[derive(Debug, Clone)]
pub enum AccountStepSupplyCheck {
    ExactReachable {
        split: Vec<(String, f64)>,
    },
    InsufficientUnlocked {
        total_unlocked: f64,
    },
    StepGridUnreachable {
        total_unlocked: f64,
        nearest_reachable: Vec<f64>,
        step_summary: String,
    },
    SearchIncomplete {
        total_unlocked: f64,
    },
}

fn gcd_u64_supply(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Shared exact bounded subset-sum reachability check for multi-account share supply under
/// per-account unlocked ceilings and step/lot granularities. Used by both read-only inventory
/// follow-ups (`ExplainAccountInventory`) and explicit share-trim edits (`EditPosition`).
pub fn check_accounts_can_supply_shares(
    accounts: &[(String, f64, f64)],
    requested_shares: f64,
) -> AccountStepSupplyCheck {
    const TICKS_PER_SHARE: f64 = 10_000.0;
    const MAX_SUPPLY_STATES: usize = 50_000;
    const MAX_SUPPLY_TRANSITIONS: usize = 500_000;

    let total_unlocked: f64 = accounts.iter().map(|(_, u, _)| u.max(0.0)).sum();
    if !requested_shares.is_finite() || requested_shares <= 0.0 {
        return AccountStepSupplyCheck::StepGridUnreachable {
            total_unlocked,
            nearest_reachable: Vec::new(),
            step_summary: String::new(),
        };
    }
    if requested_shares > total_unlocked + 1e-9 {
        return AccountStepSupplyCheck::InsufficientUnlocked { total_unlocked };
    }

    let mut active: Vec<(String, f64, f64, u64, usize)> = Vec::new();
    let mut step_parts: Vec<String> = Vec::new();
    let mut step_gcd: u64 = 0;

    for (label, unlocked_raw, step_raw) in accounts {
        let unlocked = unlocked_raw.max(0.0);
        let step = step_raw.max(1e-4);
        let max_k = ((unlocked / step) + 1e-9).floor().max(0.0) as usize;
        if max_k == 0 {
            continue;
        }
        let step_ticks = (step * TICKS_PER_SHARE).round().max(1.0) as u64;
        step_gcd = if step_gcd == 0 {
            step_ticks
        } else {
            gcd_u64_supply(step_gcd, step_ticks)
        };
        let step_fmt = if (step - step.round()).abs() < 1e-6 {
            format!("{step:.0}")
        } else {
            format!("{step:.2}")
        };
        let cap_sh = (max_k as f64) * step;
        let cap_fmt = if (cap_sh - cap_sh.round()).abs() < 1e-6 {
            format!("{cap_sh:.0}")
        } else {
            format!("{cap_sh:.2}")
        };
        step_parts.push(format!("{label}: step {step_fmt} (max {cap_fmt})"));
        active.push((label.clone(), unlocked, step, step_ticks, max_k));
    }

    let step_summary = if step_parts.is_empty() {
        "no eligible account can supply a full step".to_string()
    } else {
        step_parts.join(", ")
    };

    if active.is_empty() || step_gcd == 0 {
        return AccountStepSupplyCheck::StepGridUnreachable {
            total_unlocked,
            nearest_reachable: Vec::new(),
            step_summary,
        };
    }

    let req_ticks_f = requested_shares * TICKS_PER_SHARE;
    let req_ticks_exact = (req_ticks_f - req_ticks_f.round()).abs() < 1e-3;
    let req_ticks = req_ticks_f.round().max(0.0) as u64;
    let exact_divisible = req_ticks_exact && req_ticks.is_multiple_of(step_gcd);
    let req_units_opt = if exact_divisible {
        Some((req_ticks / step_gcd) as usize)
    } else {
        None
    };

    let quantum_shares = (step_gcd as f64) / TICKS_PER_SHARE;
    let max_step_units: usize = active
        .iter()
        .map(|(_, _, _, st, _)| (st / step_gcd) as usize)
        .max()
        .unwrap_or(1);
    let total_supply_units: usize = active
        .iter()
        .map(|(_, _, _, st, mk)| ((st / step_gcd) as usize).saturating_mul(*mk))
        .sum();
    let req_ceil_units = req_ticks.div_ceil(step_gcd) as usize;
    let cap_units = total_supply_units.min(req_ceil_units.saturating_add(max_step_units));

    if cap_units > MAX_SUPPLY_STATES {
        return AccountStepSupplyCheck::SearchIncomplete { total_unlocked };
    }

    // dp[u] = Some((account_idx_used, k_taken, prev_u))
    let mut dp: Vec<Option<(usize, usize, usize)>> = vec![None; cap_units + 1];
    dp[0] = Some((usize::MAX, 0, 0));
    let mut transitions: usize = 0;

    for (ai, (_, _, _, st, max_k)) in active.iter().enumerate() {
        let u_step = (st / step_gcd) as usize;
        if u_step == 0 || *max_k == 0 {
            continue;
        }
        let mut next_dp = dp.clone();
        for (u, state) in dp.iter().enumerate() {
            if state.is_none() {
                continue;
            }
            for k in 1..=*max_k {
                transitions += 1;
                if transitions > MAX_SUPPLY_TRANSITIONS {
                    return AccountStepSupplyCheck::SearchIncomplete { total_unlocked };
                }
                let nu = u.saturating_add(k.saturating_mul(u_step));
                if nu > cap_units {
                    break;
                }
                if next_dp[nu].is_none() {
                    next_dp[nu] = Some((ai, k, u));
                }
            }
        }
        dp = next_dp;
    }

    if let Some(target_u) = req_units_opt {
        if target_u <= cap_units && dp[target_u].is_some() {
            let mut per_acct = vec![0.0_f64; active.len()];
            let mut cur = target_u;
            while cur > 0 {
                if let Some((ai, k, prev)) = dp[cur] {
                    if ai < active.len() {
                        per_acct[ai] += (k as f64) * active[ai].2;
                    }
                    cur = prev;
                } else {
                    break;
                }
            }
            let split: Vec<(String, f64)> = active
                .iter()
                .enumerate()
                .filter_map(|(i, (lbl, _, _, _, _))| {
                    (per_acct[i] > 1e-9).then_some((lbl.clone(), per_acct[i]))
                })
                .collect();
            return AccountStepSupplyCheck::ExactReachable { split };
        }
    }

    // Collect nearest strictly-lower (>0) and strictly-higher reachable share counts.
    let mut lower_near: Option<f64> = None;
    let mut upper_near: Option<f64> = None;
    for (u, state) in dp.iter().enumerate().skip(1) {
        if state.is_none() {
            continue;
        }
        let sh = (u as f64) * quantum_shares;
        if sh < requested_shares - 1e-6 {
            lower_near = Some(sh);
        } else if sh > requested_shares + 1e-6 && upper_near.is_none() {
            upper_near = Some(sh);
        }
    }
    let mut nearest_reachable = Vec::new();
    if let Some(lo) = lower_near {
        nearest_reachable.push(lo);
    }
    if let Some(hi) = upper_near {
        nearest_reachable.push(hi);
    }

    AccountStepSupplyCheck::StepGridUnreachable {
        total_unlocked,
        nearest_reachable,
        step_summary,
    }
}
