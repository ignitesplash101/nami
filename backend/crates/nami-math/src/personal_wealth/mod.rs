//! Pure, deterministic Personal Wealth financial planning engine (`nami-math`).
//!
//! Responsibilities:
//! - Reconciled multicurrency household balance sheet with canonical identity deduplication,
//!   control-total checks, time-travel protection (`<= as_of_date`), and double-deduction guards.
//! - Non-overlapping net-worth change waterfall reconciliation.
//! - Cashflow accounting (household / business / combined, card purchase vs settlement,
//!   internal transfer elimination, loan interest vs principal, summary vs itemized dedup,
//!   actual vs normalized spend) and dual liquidity runway + dated forward cash calendar.
//! - Single-allocation goal funding engine with currency locks, home-purchase amortization,
//!   rate resets, and plan comparisons.
//! - Unified monthly trajectory engine shared by deterministic projections (with zero-return
//!   baseline) and seeded long-horizon Monte Carlo simulations (exact zero-volatility parity,
//!   matched comparison paths, bounded batches, cooperative cancellation, zero network/AI I/O).
//! - Integrated household stress engine reconciling position price, FX, compounded interaction,
//!   property, liability rate, income/payment impacts, and unmodeled exposure.
//! - Deterministic explainable insights ($0 AI).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use blake2::{Blake2s256, Digest};
use chrono::{Datelike, NaiveDate, Utc};
use indexmap::IndexMap;
use nalgebra::Matrix3;
use rand::rngs::StdRng;
use rand::SeedableRng;

use crate::linalg::sample_standard_normal;

use nami_core::errors::{NamiError, Result};
use nami_core::personal_wealth::{
    round_currency, AmbiguousMatchNote, BalanceSheetExclusion, BalanceSheetInclusion,
    CashflowAnalysisResult, CashflowEntryRecord, CashflowKind, CashflowMonthlySummary,
    ControlCheckVariance, CurrencyLiquiditySummary, DeterministicProjectionResult, EntityScope,
    EntityViewMode, FinancialGoalRecord, ForwardCashCalendarEntry, GoalFundingAssessment, GoalKind,
    GoalMonteCarloOutcome, GoalPortfolioSummary, HouseholdBalanceSheet, HouseholdConfigRecord,
    HouseholdStressResult, HouseholdStressSpec, LiquidityRunwayResult, MeasureDefinition,
    MonteCarloConfig, MonteCarloPercentileBand, MonteCarloSimulationResult, MonthlyProjectionPoint,
    MortgageTerms, NetWorthChangeWaterfall, NetWorthHistoryPoint, PlanComparisonResult,
    PlanGoalDiffRow, PlanningAssumptions, QuoteBasis, RecurrenceCadence, RecurringCommitmentRecord,
    ReservePolicyRecord, ReviewStatus, SnapshotItem, SnapshotScope, StressComponentReconciliation,
    StressPositionImpact, TimelineEvent, TimelineEventKind, WealthAccountKind, WealthAccountRecord,
    WealthHistoryResponse, WealthInsight, WealthInsightSeverity, WealthInsightsResponse,
    WealthLiquidityTier, WealthPlanRecord, WealthRunManifest, WealthSnapshotRecord,
    DETERMINISTIC_PROJECTION_VERSION, LONG_HORIZON_SAMPLER_VERSION, PERSONAL_WEALTH_DISCLAIMER,
    PERSONAL_WEALTH_SCHEMA_VERSION,
};

/// Lightweight pre-marked position adapter supplied by `personal_wealth_service` from
/// `wealth_service::evaluate_selector_mtm`, keeping `nami-math` completely pure.
#[derive(Debug, Clone)]
pub struct LinkedPortfolioItem {
    pub portfolio_id: String,
    pub position_id: String,
    pub name: String,
    pub ticker: Option<String>,
    pub account_kind: WealthAccountKind,
    pub entity_scope: EntityScope,
    pub member_label: Option<String>,
    pub currency: String,
    pub is_liability: bool,
    pub units: Option<f64>,
    pub quote_basis: QuoteBasis,
    pub unit_price: Option<f64>,
    pub reported_value: Option<f64>,
    pub liquidity_tier: WealthLiquidityTier,
    pub risk_modeled: bool,
    pub valuation_as_of: Option<NaiveDate>,
    pub source_system: String,
    pub lot_key: Option<String>,
    pub tax_wrapper: Option<String>,
    pub locked: bool,
    pub tags: Vec<String>,
}

/// Resolve cross FX rate (`to_ccy` units per 1 `from_ccy` unit) from a `units_per_1_usd` table.
/// Fails closed (`None`) if either currency rate is absent or non-positive.
pub fn fx_rate_between(
    from_ccy: &str,
    to_ccy: &str,
    fx_per_usd: &IndexMap<String, f64>,
) -> Option<f64> {
    let from = from_ccy.trim().to_ascii_uppercase();
    let to = to_ccy.trim().to_ascii_uppercase();
    if from == to {
        return Some(1.0);
    }
    let from_per_usd = if from == "USD" {
        1.0
    } else {
        *fx_per_usd.get(&from)?
    };
    let to_per_usd = if to == "USD" {
        1.0
    } else {
        *fx_per_usd.get(&to)?
    };
    if !from_per_usd.is_finite()
        || !to_per_usd.is_finite()
        || from_per_usd <= 0.0
        || to_per_usd <= 0.0
    {
        return None;
    }
    Some(to_per_usd / from_per_usd)
}

/// Add `months` calendar months to `date`, clamping day-of-month cleanly (no invalid dates).
pub fn add_months(date: NaiveDate, months: u32) -> NaiveDate {
    let total_months = date.year() * 12 + (date.month0() as i32) + (months as i32);
    let year = total_months.div_euclid(12);
    let month0 = total_months.rem_euclid(12) as u32;
    let month = month0 + 1;
    let max_day = days_in_month(year, month);
    let day = date.day().min(max_day);
    NaiveDate::from_ymd_opt(year, month, day).unwrap_or(date)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let cur = NaiveDate::from_ymd_opt(year, month, 1);
    match (cur, next) {
        (Some(c), Some(n)) => (n - c).num_days().max(28) as u32,
        _ => 28,
    }
}

/// Compute whole calendar months from `start` to `end` (0 if `end <= start`).
pub fn months_between(start: NaiveDate, end: NaiveDate) -> u32 {
    if end <= start {
        return 0;
    }
    let raw = (end.year() - start.year()) * 12 + (end.month() as i32 - start.month() as i32);
    let adjusted = if end.day() < start.day() && raw > 0 {
        raw - 1
    } else {
        raw
    };
    adjusted.max(0) as u32
}

/// Number of the first monthly step on or after `date`, or `None` when `date` is not in the
/// future: anything dated up to `as_of_date` is already in the balances.
pub(crate) fn monthly_step_for(as_of_date: NaiveDate, date: NaiveDate) -> Option<u32> {
    let whole = months_between(as_of_date, date);
    (date > as_of_date).then(|| whole + u32::from(add_months(as_of_date, whole) < date))
}

/// Deterministic short SHA/Blake2 digest helper for manifests and deduplication.
pub fn short_digest(input: &str) -> String {
    let mut hasher = Blake2s256::new();
    hasher.update(input.as_bytes());
    let out = hasher.finalize();
    let mut s = String::with_capacity(16);
    for b in &out[..8] {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Standard fixed-rate amortizing monthly payment formula.
pub fn monthly_mortgage_payment(principal: f64, annual_apr: f64, term_months: u32) -> f64 {
    if principal <= 0.0 || term_months == 0 {
        return 0.0;
    }
    let r = (annual_apr / 12.0).max(0.0);
    if r <= 1e-12 {
        return principal / f64::from(term_months);
    }
    let factor = (1.0 + r).powi(term_months as i32);
    principal * (r * factor) / (factor - 1.0)
}

/// Remaining mortgage principal after `elapsed_months` scheduled payments.
pub fn remaining_mortgage_balance(
    principal: f64,
    annual_apr: f64,
    term_months: u32,
    elapsed_months: u32,
) -> f64 {
    if principal <= 0.0 || term_months == 0 || elapsed_months >= term_months {
        return 0.0;
    }
    let pmt = monthly_mortgage_payment(principal, annual_apr, term_months);
    let r = (annual_apr / 12.0).max(0.0);
    let mut bal = principal;
    for _ in 0..elapsed_months {
        let interest = bal * r;
        let princ = (pmt - interest).max(0.0);
        bal = (bal - princ).max(0.0);
    }
    bal
}

mod balance_sheet;
mod cashflow;
mod goals;
mod history;
mod loans;
mod projection;
mod stress_insights;

#[allow(unused_imports)]
pub use balance_sheet::*;
#[allow(unused_imports)]
pub use cashflow::*;
#[allow(unused_imports)]
pub use goals::*;
#[allow(unused_imports)]
pub use history::*;
use loans::*;
#[allow(unused_imports)]
pub use projection::*;
#[allow(unused_imports)]
pub use stress_insights::*;

#[cfg(test)]
mod tests;
