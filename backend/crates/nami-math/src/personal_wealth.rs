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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use blake2::{Blake2s256, Digest};
use chrono::{Datelike, NaiveDate, Utc};
use indexmap::IndexMap;
use nalgebra::Matrix3;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use nami_core::errors::{NamiError, Result};
use nami_core::personal_wealth::{
    round_currency, AmbiguousMatchNote, BalanceSheetExclusion, BalanceSheetInclusion,
    CashflowAnalysisResult, CashflowEntryRecord, CashflowKind, CashflowMonthlySummary,
    ControlCheckVariance, CurrencyLiquiditySummary, DeterministicProjectionResult, EntityScope,
    EntityViewMode, FinancialGoalRecord, ForwardCashCalendarEntry, GoalFundingAssessment,
    GoalMonteCarloOutcome, GoalPortfolioSummary, HouseholdBalanceSheet, HouseholdConfigRecord,
    HouseholdStressResult, HouseholdStressSpec, LiquidityRunwayResult, MeasureDefinition,
    MonteCarloConfig, MonteCarloPercentileBand, MonteCarloSimulationResult, MonthlyProjectionPoint,
    NetWorthChangeWaterfall, NetWorthHistoryPoint, PlanComparisonResult, PlanGoalDiffRow,
    PlanningAssumptions, QuoteBasis, RecurrenceCadence, RecurringCommitmentRecord,
    ReservePolicyRecord, ReviewStatus, SnapshotScope, StressComponentReconciliation,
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

// ============================================================================
// 1. Reconciled Household Balance Sheet & Deduplication
// ============================================================================

#[derive(Debug, Clone)]
struct CandidateLine {
    canonical_key: String,
    item_id: String,
    name: String,
    ticker: Option<String>,
    account_kind: WealthAccountKind,
    entity_scope: EntityScope,
    member_label: Option<String>,
    currency: String,
    is_liability: bool,
    units: Option<f64>,
    quote_basis: QuoteBasis,
    unit_price: Option<f64>,
    native_value: Option<f64>,
    value_only: bool,
    liquidity_tier: WealthLiquidityTier,
    risk_modeled: bool,
    source_system: String,
    valuation_as_of: Option<NaiveDate>,
    available_from_date: Option<NaiveDate>,
    maturity_date: Option<NaiveDate>,
    restrictions: Vec<String>,
    monthly_debt_service: f64,
    lot_key: Option<String>,
    tags: Vec<String>,
    priority_rank: u8,
}

/// Inputs required to evaluate the canonical household balance sheet.
pub struct BalanceSheetInput<'a> {
    pub household: &'a HouseholdConfigRecord,
    pub accounts: &'a [WealthAccountRecord],
    pub snapshots: &'a [WealthSnapshotRecord],
    pub linked_positions: &'a [LinkedPortfolioItem],
    pub reserves: &'a [ReservePolicyRecord],
    pub goals: &'a [FinancialGoalRecord],
    pub fx_per_usd: &'a IndexMap<String, f64>,
    pub as_of_date: NaiveDate,
    pub reporting_currency: &'a str,
    pub entity_view: EntityViewMode,
    pub stale_days_threshold: i64,
}

fn balance_sheet_definitions(reporting_currency: &str) -> Vec<MeasureDefinition> {
    vec![
        MeasureDefinition {
            key: "gross_assets".into(),
            label: "Gross assets".into(),
            formula: "Sum of deduplicated owned asset items (excluding aggregates & future commitments)".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "liabilities".into(),
            label: "Liabilities".into(),
            formula: "Sum of drawn debts & card balances expressed as positive amounts owed".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "net_worth".into(),
            label: "Net worth".into(),
            formula: "Gross assets - Liabilities (reserves & card set-asides never deduct twice)".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "liquid_assets".into(),
            label: "Liquid assets".into(),
            formula: "Immediate cash + Near-cash + Marketable securities (before sale/FX costs)".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "available_cash_after_commitments".into(),
            label: "Available cash after commitments".into(),
            formula: "Cash on hand (Immediate + Near-cash) - Protected reserves - Card set-asides (once) - Goal earmarks".into(),
            period_or_basis: format!("Base currency only & all-currency spot in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "investable_assets".into(),
            label: "Investable assets".into(),
            formula: "Marketable assets + positive free cash after reserves, card set-asides, and goal earmarks".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
        MeasureDefinition {
            key: "restricted_wealth".into(),
            label: "Restricted wealth".into(),
            formula: "Pensions and restricted savings with delayed access dates".into(),
            period_or_basis: format!("Point-in-time in {reporting_currency}"),
        },
    ]
}

fn canonical_key_for_account(a: &WealthAccountRecord) -> String {
    if let (Some(pid), Some(pos_id)) = (
        a.source_lineage.linked_portfolio_id.as_deref(),
        a.source_lineage.linked_position_id.as_deref(),
    ) {
        return format!("portfolio::{pid}::{pos_id}");
    }
    let lot = a.source_lineage.lot_key.as_deref().unwrap_or("");
    if let Some(ext) = a
        .source_lineage
        .external_account_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return format!("external::{ext}::{lot}");
    }
    format!("account::{}::{lot}", a.account_id)
}

fn canonical_key_for_linked(item: &LinkedPortfolioItem) -> String {
    let lot = item.lot_key.as_deref().unwrap_or("");
    format!(
        "portfolio::{}::{}::{lot}",
        item.portfolio_id, item.position_id
    )
}

/// Compute a reconciled, deduplicated, explainable household balance sheet as of `as_of_date`.
pub fn compute_household_balance_sheet(input: &BalanceSheetInput<'_>) -> HouseholdBalanceSheet {
    let rep_ccy = input.reporting_currency.trim().to_ascii_uppercase();
    let mut exclusions: Vec<BalanceSheetExclusion> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut control_totals_raw: Vec<nami_core::personal_wealth::ControlTotalEntry> = Vec::new();

    // Map canonical_key -> selected CandidateLine (keeping latest valuation_as_of <= as_of_date)
    let mut selected: IndexMap<String, CandidateLine> = IndexMap::new();
    let mut used_snapshot_ids: Vec<String> = Vec::new();
    let mut future_commitments_total = 0.0_f64;

    let mut insert_or_supersede =
        |cand: CandidateLine, exclusions: &mut Vec<BalanceSheetExclusion>| {
            if let Some(existing) = selected.get(&cand.canonical_key) {
                let existing_date = existing.valuation_as_of;
                let cand_date = cand.valuation_as_of;
                let replace = match (cand_date, existing_date) {
                    (Some(cd), Some(ed)) => {
                        cd > ed || (cd == ed && cand.priority_rank > existing.priority_rank)
                    }
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => cand.priority_rank > existing.priority_rank,
                };
                if replace {
                    exclusions.push(BalanceSheetExclusion {
                        item_id: existing.item_id.clone(),
                        name: existing.name.clone(),
                        currency: existing.currency.clone(),
                        native_value: existing.native_value,
                        reason_code: "superseded_snapshot".into(),
                        explanation: format!(
                            "Superseded by newer or higher-precedence record '{}' for canonical key '{}'.",
                            cand.item_id, cand.canonical_key
                        ),
                    });
                    selected.insert(cand.canonical_key.clone(), cand);
                } else {
                    exclusions.push(BalanceSheetExclusion {
                        item_id: cand.item_id.clone(),
                        name: cand.name.clone(),
                        currency: cand.currency.clone(),
                        native_value: cand.native_value,
                        reason_code: "duplicate_or_superseded".into(),
                        explanation: format!(
                            "Deduplicated against canonical key '{}' already represented by '{}'.",
                            cand.canonical_key, existing.item_id
                        ),
                    });
                }
            } else {
                selected.insert(cand.canonical_key.clone(), cand);
            }
        };

    // 1. Direct household accounts & manual assets/liabilities
    for acct in input.accounts {
        if acct.archived {
            exclusions.push(BalanceSheetExclusion {
                item_id: acct.account_id.clone(),
                name: acct.name.clone(),
                currency: acct.currency.clone(),
                native_value: acct.native_valuation(),
                reason_code: "archived".into(),
                explanation: "Archived account excluded from active balance sheet.".into(),
            });
            continue;
        }
        if !input.entity_view.matches(acct.entity_scope) {
            exclusions.push(BalanceSheetExclusion {
                item_id: acct.account_id.clone(),
                name: acct.name.clone(),
                currency: acct.currency.clone(),
                native_value: acct.native_valuation(),
                reason_code: "entity_scope_filtered".into(),
                explanation: format!(
                    "Excluded by entity view filter (account scope {:?}).",
                    acct.entity_scope
                ),
            });
            continue;
        }
        if acct.valuation_as_of.is_some_and(|d| d > input.as_of_date) {
            exclusions.push(BalanceSheetExclusion {
                item_id: acct.account_id.clone(),
                name: acct.name.clone(),
                currency: acct.currency.clone(),
                native_value: acct.native_valuation(),
                reason_code: "future_observation_excluded".into(),
                explanation: format!(
                    "Valuation date {} is after as_of_date {}; excluded to prevent look-ahead.",
                    acct.valuation_as_of.unwrap(),
                    input.as_of_date
                ),
            });
            continue;
        }
        if acct.source_lineage.is_aggregate_total {
            if let Some(v) = acct.native_valuation() {
                control_totals_raw.push(nami_core::personal_wealth::ControlTotalEntry {
                    label: acct.name.clone(),
                    category: format!("{:?}", acct.account_kind),
                    reported_total: v,
                    currency: acct.currency.clone(),
                    as_of_date: acct.valuation_as_of,
                });
            }
            exclusions.push(BalanceSheetExclusion {
                item_id: acct.account_id.clone(),
                name: acct.name.clone(),
                currency: acct.currency.clone(),
                native_value: acct.native_valuation(),
                reason_code: "aggregate_control_only".into(),
                explanation: "Aggregate/category total used strictly for control checks, never added to itemized assets.".into(),
            });
            continue;
        }
        if acct.effective_is_future_commitment() {
            if let Some(v) = acct.native_valuation() {
                if let Some(fx) = fx_rate_between(&acct.currency, &rep_ccy, input.fx_per_usd) {
                    future_commitments_total += v.abs() * fx;
                }
            }
            exclusions.push(BalanceSheetExclusion {
                item_id: acct.account_id.clone(),
                name: acct.name.clone(),
                currency: acct.currency.clone(),
                native_value: acct.native_valuation(),
                reason_code: "future_commitment_excluded".into(),
                explanation: "Future purchase commitment tracked separately from owned property and drawn debt.".into(),
            });
            continue;
        }

        let debt_service = acct
            .mortgage_terms
            .as_ref()
            .map(|m| {
                m.monthly_payment.unwrap_or_else(|| {
                    let bal = acct.native_valuation().unwrap_or(0.0);
                    monthly_mortgage_payment(
                        bal,
                        m.interest_rate_apr,
                        m.remaining_months.unwrap_or(240),
                    )
                })
            })
            .unwrap_or(0.0);

        let cand = CandidateLine {
            canonical_key: canonical_key_for_account(acct),
            item_id: acct.account_id.clone(),
            name: acct.name.clone(),
            ticker: acct.ticker.clone(),
            account_kind: acct.account_kind,
            entity_scope: acct.entity_scope,
            member_label: acct.member_label.clone(),
            currency: acct.currency.to_ascii_uppercase(),
            is_liability: acct.effective_is_liability(),
            units: acct.units,
            quote_basis: acct.quote_basis,
            unit_price: acct.unit_price,
            native_value: acct.native_valuation(),
            value_only: acct.is_value_only(),
            liquidity_tier: acct.liquidity_tier,
            risk_modeled: acct.risk_modeled,
            source_system: if acct.source_lineage.source_system.is_empty() {
                acct.valuation_source.clone()
            } else {
                acct.source_lineage.source_system.clone()
            },
            valuation_as_of: acct.valuation_as_of,
            available_from_date: acct.available_from_date,
            maturity_date: acct.maturity_date,
            restrictions: acct.restrictions.clone(),
            monthly_debt_service: debt_service,
            lot_key: acct.source_lineage.lot_key.clone(),
            tags: acct.tags.clone(),
            priority_rank: 2,
        };
        insert_or_supersede(cand, &mut exclusions);
    }

    // 2. Linked saved portfolios / groups / tag selections (deduplicated by portfolio_id + position_id)
    for lp in input.linked_positions {
        if !input.entity_view.matches(lp.entity_scope) {
            continue;
        }
        if lp.valuation_as_of.is_some_and(|d| d > input.as_of_date) {
            exclusions.push(BalanceSheetExclusion {
                item_id: format!("{}:{}", lp.portfolio_id, lp.position_id),
                name: lp.name.clone(),
                currency: lp.currency.clone(),
                native_value: lp.reported_value,
                reason_code: "future_observation_excluded".into(),
                explanation: "Linked position valuation date exceeds requested as_of_date.".into(),
            });
            continue;
        }
        let native_val = match lp.quote_basis {
            QuoteBasis::PerUnit => lp
                .units
                .zip(lp.unit_price)
                .map(|(u, p)| u * p)
                .or(lp.reported_value),
            QuoteBasis::Per10000Units => lp
                .units
                .zip(lp.unit_price)
                .map(|(u, p)| (u / 10_000.0) * p)
                .or(lp.reported_value),
            QuoteBasis::ValueOnly | QuoteBasis::FaceValue => lp
                .reported_value
                .or_else(|| lp.units.zip(lp.unit_price).map(|(u, p)| u * p)),
        }
        .map(|v| if lp.is_liability { v.abs() } else { v });

        let cand = CandidateLine {
            canonical_key: canonical_key_for_linked(lp),
            item_id: format!("linked:{}:{}", lp.portfolio_id, lp.position_id),
            name: lp.name.clone(),
            ticker: lp.ticker.clone(),
            account_kind: lp.account_kind,
            entity_scope: lp.entity_scope,
            member_label: lp.member_label.clone(),
            currency: lp.currency.to_ascii_uppercase(),
            is_liability: lp.is_liability,
            units: lp.units,
            quote_basis: lp.quote_basis,
            unit_price: lp.unit_price,
            native_value: native_val,
            value_only: lp.quote_basis == QuoteBasis::ValueOnly || lp.units.is_none(),
            liquidity_tier: lp.liquidity_tier,
            risk_modeled: lp.risk_modeled,
            source_system: lp.source_system.clone(),
            valuation_as_of: lp.valuation_as_of,
            available_from_date: None,
            maturity_date: None,
            restrictions: if lp.locked {
                vec!["locked_account".into()]
            } else {
                vec![]
            },
            monthly_debt_service: 0.0,
            lot_key: lp.lot_key.clone(),
            tags: lp.tags.clone(),
            priority_rank: 3,
        };
        insert_or_supersede(cand, &mut exclusions);
    }

    // 3. Dated snapshots (strictly <= as_of_date, sorted oldest -> newest so newer supersedes older)
    let mut ordered_snaps: Vec<&WealthSnapshotRecord> =
        input.snapshots.iter().filter(|s| !s.archived).collect();
    ordered_snaps.sort_by_key(|s| (s.as_of_date, s.created_at));

    for snap in ordered_snaps {
        if snap.as_of_date > input.as_of_date {
            exclusions.push(BalanceSheetExclusion {
                item_id: snap.snapshot_id.clone(),
                name: snap.source_label.clone(),
                currency: rep_ccy.clone(),
                native_value: None,
                reason_code: "future_observation_excluded".into(),
                explanation: format!(
                    "Snapshot dated {} exceeds as_of_date {}; excluded.",
                    snap.as_of_date, input.as_of_date
                ),
            });
            continue;
        }
        control_totals_raw.extend(snap.control_totals.clone());
        if matches!(
            snap.snapshot_scope,
            SnapshotScope::ConsolidatedAggregate | SnapshotScope::CategoryControlTotal
        ) {
            for item in &snap.items {
                if let Some(v) = item.reported_value {
                    control_totals_raw.push(nami_core::personal_wealth::ControlTotalEntry {
                        label: item.name.clone(),
                        category: format!("{:?}", item.account_kind),
                        reported_total: v,
                        currency: item.currency.clone(),
                        as_of_date: Some(snap.as_of_date),
                    });
                }
                exclusions.push(BalanceSheetExclusion {
                    item_id: item.item_id.clone(),
                    name: item.name.clone(),
                    currency: item.currency.clone(),
                    native_value: item.reported_value,
                    reason_code: "aggregate_control_only".into(),
                    explanation: format!(
                        "Snapshot '{}' has aggregate/control scope ({:?}); never summed with itemized accounts.",
                        snap.snapshot_id, snap.snapshot_scope
                    ),
                });
            }
            continue;
        }

        if let Some(hd) = snap.holdings_as_of_date {
            if hd != snap.as_of_date {
                warnings.push(format!(
                    "Snapshot '{}' balance date ({}) differs from latest holdings date ({}).",
                    snap.snapshot_id, snap.as_of_date, hd
                ));
            }
        }
        used_snapshot_ids.push(snap.snapshot_id.clone());

        for item in &snap.items {
            if !input.entity_view.matches(item.entity_scope) {
                continue;
            }
            if item.source_lineage.is_aggregate_total {
                if let Some(v) = item.reported_value {
                    control_totals_raw.push(nami_core::personal_wealth::ControlTotalEntry {
                        label: item.name.clone(),
                        category: format!("{:?}", item.account_kind),
                        reported_total: v,
                        currency: item.currency.clone(),
                        as_of_date: Some(snap.as_of_date),
                    });
                }
                exclusions.push(BalanceSheetExclusion {
                    item_id: item.item_id.clone(),
                    name: item.name.clone(),
                    currency: item.currency.clone(),
                    native_value: item.reported_value,
                    reason_code: "aggregate_control_only".into(),
                    explanation: "Aggregate row inside snapshot excluded from itemized sum.".into(),
                });
                continue;
            }
            if item.is_future_commitment || item.account_kind.is_future_commitment() {
                if let Some(v) = item.reported_value {
                    if let Some(fx) = fx_rate_between(&item.currency, &rep_ccy, input.fx_per_usd) {
                        future_commitments_total += v.abs() * fx;
                    }
                }
                exclusions.push(BalanceSheetExclusion {
                    item_id: item.item_id.clone(),
                    name: item.name.clone(),
                    currency: item.currency.clone(),
                    native_value: item.reported_value,
                    reason_code: "future_commitment_excluded".into(),
                    explanation:
                        "Future commitment kept outside owned assets and drawn liabilities.".into(),
                });
                continue;
            }

            let is_liab = item.is_liability || item.account_kind.is_default_liability();
            let native_val = match item.quote_basis {
                QuoteBasis::PerUnit => item
                    .units
                    .zip(item.unit_price)
                    .map(|(u, p)| u * p)
                    .or(item.reported_value),
                QuoteBasis::Per10000Units => item
                    .units
                    .zip(item.unit_price)
                    .map(|(u, p)| (u / 10_000.0) * p)
                    .or(item.reported_value),
                QuoteBasis::ValueOnly | QuoteBasis::FaceValue => item
                    .reported_value
                    .or_else(|| item.units.zip(item.unit_price).map(|(u, p)| u * p)),
            }
            .map(|v| if is_liab { v.abs() } else { v });

            let ckey = if let (Some(pid), Some(pos_id)) = (
                item.source_lineage.linked_portfolio_id.as_deref(),
                item.source_lineage.linked_position_id.as_deref(),
            ) {
                format!("portfolio::{pid}::{pos_id}")
            } else if let Some(ext) = item
                .source_lineage
                .external_account_key
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let lot = item.source_lineage.lot_key.as_deref().unwrap_or("");
                format!("external::{ext}::{lot}")
            } else if let Some(aid) = item.account_id.as_deref() {
                let lot = item.source_lineage.lot_key.as_deref().unwrap_or("");
                format!("account::{aid}::{lot}")
            } else {
                format!("snap_item::{}", item.item_id)
            };

            let cand = CandidateLine {
                canonical_key: ckey,
                item_id: item.item_id.clone(),
                name: item.name.clone(),
                ticker: item.ticker.clone(),
                account_kind: item.account_kind,
                entity_scope: item.entity_scope,
                member_label: item.member_label.clone(),
                currency: item.currency.to_ascii_uppercase(),
                is_liability: is_liab,
                units: item.units,
                quote_basis: item.quote_basis,
                unit_price: item.unit_price,
                native_value: native_val,
                value_only: item.quote_basis == QuoteBasis::ValueOnly || item.units.is_none(),
                liquidity_tier: item
                    .liquidity_tier
                    .unwrap_or_else(|| item.account_kind.default_liquidity()),
                risk_modeled: item.risk_modeled.unwrap_or(matches!(
                    item.account_kind,
                    WealthAccountKind::Equity
                        | WealthAccountKind::BrokerageInvestment
                        | WealthAccountKind::MutualFundPer10k
                        | WealthAccountKind::DigitalAsset
                )),
                source_system: if item.source_lineage.source_system.is_empty() {
                    snap.source_label.clone()
                } else {
                    item.source_lineage.source_system.clone()
                },
                valuation_as_of: item.valuation_as_of.or(Some(snap.as_of_date)),
                available_from_date: None,
                maturity_date: None,
                restrictions: vec![],
                monthly_debt_service: 0.0,
                lot_key: item.source_lineage.lot_key.clone(),
                tags: item.tags.clone(),
                priority_rank: 1,
            };
            insert_or_supersede(cand, &mut exclusions);
        }
    }

    // Detect ambiguous cross-source duplicates without silently merging
    let mut ambiguous_matches = Vec::new();
    let mut fingerprint_groups: HashMap<(String, String, i64), Vec<&CandidateLine>> =
        HashMap::new();
    for line in selected.values() {
        if let (Some(ticker), Some(val)) = (line.ticker.as_deref(), line.native_value) {
            if line.lot_key.is_none() {
                fingerprint_groups
                    .entry((
                        ticker.to_ascii_uppercase(),
                        line.currency.clone(),
                        (val * 100.0).round() as i64,
                    ))
                    .or_default()
                    .push(line);
            }
        }
    }
    for ((ticker, ccy, _), group) in &fingerprint_groups {
        if group.len() > 1 {
            let distinct_sources: HashSet<&str> =
                group.iter().map(|g| g.source_system.as_str()).collect();
            if distinct_sources.len() > 1 {
                ambiguous_matches.push(AmbiguousMatchNote {
                    key: format!("{ticker}:{ccy}"),
                    candidate_ids: group.iter().map(|g| g.item_id.clone()).collect(),
                    description: format!(
                        "Multiple unlinked records from different sources hold {ticker} ({ccy}) with identical valuation; assign distinct lot_keys or link source_lineage explicitly."
                    ),
                });
            }
        }
    }

    // Aggregate totals & per-currency liquidity buckets
    let mut gross_assets = 0.0_f64;
    let mut liabilities = 0.0_f64;
    let mut cash_on_hand = 0.0_f64;
    let mut marketable_total = 0.0_f64;
    let mut restricted_wealth = 0.0_f64;
    let mut illiquid_assets = 0.0_f64;
    let mut risk_modeled_assets = 0.0_f64;
    let mut unmodeled_assets = 0.0_f64;
    let mut monthly_debt_service = 0.0_f64;
    let mut unknown_value_count = 0_usize;
    let mut stale_item_count = 0_usize;

    let mut by_ccy: BTreeMap<String, CurrencyLiquiditySummary> = BTreeMap::new();
    let mut inclusions: Vec<BalanceSheetInclusion> = Vec::with_capacity(selected.len());
    let mut digest_parts: Vec<String> = Vec::with_capacity(selected.len());
    let mut itemized_net_by_ccy: HashMap<String, f64> = HashMap::new();

    for line in selected.values() {
        let fx = fx_rate_between(&line.currency, &rep_ccy, input.fx_per_usd);
        let is_stale = line
            .valuation_as_of
            .is_some_and(|d| (input.as_of_date - d).num_days() > input.stale_days_threshold);
        if is_stale {
            stale_item_count += 1;
        }
        let reporting_val = match (line.native_value, fx) {
            (Some(nv), Some(rate)) => Some(round_currency(nv * rate, &rep_ccy)),
            (None, _) => {
                unknown_value_count += 1;
                warnings.push(format!(
                    "Item '{}' ({}) lacks both price and reported value; counted as unknown.",
                    line.name, line.item_id
                ));
                None
            }
            (Some(_), None) => {
                unknown_value_count += 1;
                warnings.push(format!(
                    "Missing FX rate from {} to {} for '{}'; excluded from known subtotal.",
                    line.currency, rep_ccy, line.name
                ));
                None
            }
        };

        let entry =
            by_ccy
                .entry(line.currency.clone())
                .or_insert_with(|| CurrencyLiquiditySummary {
                    currency: line.currency.clone(),
                    immediate_cash_native: 0.0,
                    near_cash_native: 0.0,
                    marketable_native: 0.0,
                    restricted_native: 0.0,
                    illiquid_native: 0.0,
                    liabilities_native: 0.0,
                    protected_reserves_native: 0.0,
                    card_settlement_set_aside_native: 0.0,
                    goal_earmarks_native: 0.0,
                    free_cash_native: 0.0,
                    free_cash_reporting: 0.0,
                    fx_to_reporting: fx,
                });

        if let (Some(nv), Some(rv)) = (line.native_value, reporting_val) {
            if line.is_liability {
                liabilities += rv;
                entry.liabilities_native += nv;
                *itemized_net_by_ccy
                    .entry(line.currency.clone())
                    .or_insert(0.0) -= nv;
                if line.account_kind == WealthAccountKind::CreditCard {
                    entry.card_settlement_set_aside_native += nv;
                }
                if line.monthly_debt_service > 0.0 {
                    if let Some(rate) = fx {
                        monthly_debt_service += line.monthly_debt_service * rate;
                    }
                }
            } else {
                gross_assets += rv;
                *itemized_net_by_ccy
                    .entry(line.currency.clone())
                    .or_insert(0.0) += nv;
                match line.liquidity_tier {
                    WealthLiquidityTier::ImmediateCash => {
                        entry.immediate_cash_native += nv;
                        cash_on_hand += rv;
                    }
                    WealthLiquidityTier::NearCash => {
                        entry.near_cash_native += nv;
                        cash_on_hand += rv;
                    }
                    WealthLiquidityTier::Marketable => {
                        entry.marketable_native += nv;
                        marketable_total += rv;
                    }
                    WealthLiquidityTier::Restricted => {
                        entry.restricted_native += nv;
                        restricted_wealth += rv;
                    }
                    WealthLiquidityTier::Illiquid => {
                        entry.illiquid_native += nv;
                        illiquid_assets += rv;
                    }
                }
                if line.risk_modeled {
                    risk_modeled_assets += rv;
                } else {
                    unmodeled_assets += rv;
                }
            }
        }

        digest_parts.push(format!(
            "{}:{}:{:?}:{:?}",
            line.canonical_key, line.currency, line.native_value, line.valuation_as_of
        ));

        inclusions.push(BalanceSheetInclusion {
            item_id: line.item_id.clone(),
            name: line.name.clone(),
            account_kind: line.account_kind,
            entity_scope: line.entity_scope,
            member_label: line.member_label.clone(),
            currency: line.currency.clone(),
            is_liability: line.is_liability,
            liquidity_tier: line.liquidity_tier,
            quote_basis: line.quote_basis,
            units: line.units,
            unit_price: line.unit_price,
            native_value: line.native_value.map(|v| round_currency(v, &line.currency)),
            reporting_value: reporting_val,
            value_only: line.value_only,
            risk_modeled: line.risk_modeled,
            source_system: line.source_system.clone(),
            valuation_as_of: line.valuation_as_of,
            is_stale,
            available_from_date: line.available_from_date,
            maturity_date: line.maturity_date,
            restrictions: line.restrictions.clone(),
            tags: line.tags.clone(),
        });
    }

    // Apply separate protected reserve policies ONCE per currency (never double-deducted)
    for res in input
        .reserves
        .iter()
        .filter(|r| !r.archived && r.protected_from_spending && r.target_amount > 0.0)
    {
        let ccy = res.currency.to_ascii_uppercase();
        let fx = fx_rate_between(&ccy, &rep_ccy, input.fx_per_usd);
        let entry = by_ccy
            .entry(ccy.clone())
            .or_insert_with(|| CurrencyLiquiditySummary {
                currency: ccy.clone(),
                immediate_cash_native: 0.0,
                near_cash_native: 0.0,
                marketable_native: 0.0,
                restricted_native: 0.0,
                illiquid_native: 0.0,
                liabilities_native: 0.0,
                protected_reserves_native: 0.0,
                card_settlement_set_aside_native: 0.0,
                goal_earmarks_native: 0.0,
                free_cash_native: 0.0,
                free_cash_reporting: 0.0,
                fx_to_reporting: fx,
            });
        entry.protected_reserves_native += res.target_amount;
    }

    // Track explicit goal cash earmarks ONCE per currency (capped at available cash per account/ccy)
    let mut earmarked_account_ids: HashSet<String> = HashSet::new();
    for goal in input.goals.iter().filter(|g| !g.archived) {
        let ccy = goal.currency.to_ascii_uppercase();
        let mut goal_earmark = 0.0_f64;
        if let Some(override_amt) = goal.reserved_amount_override.filter(|v| *v > 0.0) {
            goal_earmark += override_amt;
        } else {
            for aid in &goal.reserved_account_ids {
                if earmarked_account_ids.insert(aid.clone()) {
                    for inc in &inclusions {
                        if inc.item_id == *aid
                            && !inc.is_liability
                            && inc.currency == ccy
                            && matches!(
                                inc.liquidity_tier,
                                WealthLiquidityTier::ImmediateCash | WealthLiquidityTier::NearCash
                            )
                        {
                            goal_earmark += inc.native_value.unwrap_or(0.0);
                        }
                    }
                }
            }
        }
        if goal_earmark > 0.0 {
            if let Some(entry) = by_ccy.get_mut(&ccy) {
                let cash_pool = entry.immediate_cash_native + entry.near_cash_native;
                let max_additional = (cash_pool
                    - entry.protected_reserves_native
                    - entry.card_settlement_set_aside_native
                    - entry.goal_earmarks_native)
                    .max(0.0);
                entry.goal_earmarks_native += goal_earmark.min(max_additional);
            }
        }
    }

    // Finalize free cash per currency and reporting aggregates
    let mut protected_reserves_rep = 0.0_f64;
    let mut card_set_aside_rep = 0.0_f64;
    let mut goal_earmarks_rep = 0.0_f64;
    let mut free_cash_base_only = 0.0_f64;
    let mut free_cash_all_spot = 0.0_f64;
    let mut liquidity_by_currency = Vec::with_capacity(by_ccy.len());

    for (_, mut row) in by_ccy {
        row.immediate_cash_native = round_currency(row.immediate_cash_native, &row.currency);
        row.near_cash_native = round_currency(row.near_cash_native, &row.currency);
        row.marketable_native = round_currency(row.marketable_native, &row.currency);
        row.restricted_native = round_currency(row.restricted_native, &row.currency);
        row.illiquid_native = round_currency(row.illiquid_native, &row.currency);
        row.liabilities_native = round_currency(row.liabilities_native, &row.currency);
        row.protected_reserves_native =
            round_currency(row.protected_reserves_native, &row.currency);
        row.card_settlement_set_aside_native =
            round_currency(row.card_settlement_set_aside_native, &row.currency);
        row.goal_earmarks_native = round_currency(row.goal_earmarks_native, &row.currency);
        row.free_cash_native = round_currency(
            row.immediate_cash_native + row.near_cash_native
                - row.protected_reserves_native
                - row.card_settlement_set_aside_native
                - row.goal_earmarks_native,
            &row.currency,
        );
        if let Some(rate) = row.fx_to_reporting {
            row.free_cash_reporting = round_currency(row.free_cash_native * rate, &rep_ccy);
            protected_reserves_rep += row.protected_reserves_native * rate;
            card_set_aside_rep += row.card_settlement_set_aside_native * rate;
            goal_earmarks_rep += row.goal_earmarks_native * rate;
            free_cash_all_spot += row.free_cash_reporting;
            if row.currency == rep_ccy {
                free_cash_base_only = row.free_cash_reporting;
            }
        }
        liquidity_by_currency.push(row);
    }

    // Control total checks (compare aggregate control rows against itemized totals without adding)
    let mut control_checks = Vec::new();
    for ct in control_totals_raw {
        let ccy = ct.currency.to_ascii_uppercase();
        let itemized = *itemized_net_by_ccy.get(&ccy).unwrap_or(&0.0);
        let variance = round_currency(ct.reported_total - itemized, &ccy);
        let status = if variance.abs() <= 1.0 {
            "matched".to_string()
        } else {
            "variance".to_string()
        };
        control_checks.push(ControlCheckVariance {
            label: ct.label,
            currency: ccy,
            control_total: round_currency(ct.reported_total, &ct.currency),
            itemized_total: round_currency(itemized, &ct.currency),
            variance,
            status,
        });
    }

    gross_assets = round_currency(gross_assets, &rep_ccy);
    liabilities = round_currency(liabilities, &rep_ccy);
    let net_worth = round_currency(gross_assets - liabilities, &rep_ccy);
    cash_on_hand = round_currency(cash_on_hand, &rep_ccy);
    marketable_total = round_currency(marketable_total, &rep_ccy);
    let liquid_assets = round_currency(cash_on_hand + marketable_total, &rep_ccy);
    let investable_assets =
        round_currency(marketable_total + free_cash_all_spot.max(0.0), &rep_ccy);
    restricted_wealth = round_currency(restricted_wealth, &rep_ccy);
    illiquid_assets = round_currency(illiquid_assets, &rep_ccy);

    let data_complete = unknown_value_count == 0;
    let subtotal_label = if data_complete {
        "Reconciled total".to_string()
    } else {
        format!("Known subtotal ({unknown_value_count} item(s) missing valuation or FX)")
    };

    digest_parts.sort();
    let holdings_digest = short_digest(&digest_parts.join("|"));
    let manifest = WealthRunManifest {
        run_ref: format!(
            "bs_{}_{}",
            input.as_of_date.format("%Y%m%d"),
            short_digest(&format!(
                "{}:{}:{}",
                input.household.household_id, rep_ccy, holdings_digest
            ))
        ),
        household_id: input.household.household_id.clone(),
        as_of_date: input.as_of_date.format("%Y-%m-%d").to_string(),
        reporting_currency: rep_ccy.clone(),
        entity_view: input.entity_view,
        engine_version: nami_core::NAMI_ENGINE_VERSION.to_string(),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        fx_as_of_date: input
            .household
            .fx_as_of_date
            .map(|d| d.format("%Y-%m-%d").to_string()),
        fx_rates_per_usd: input.fx_per_usd.clone(),
        snapshot_ids: used_snapshot_ids,
        linked_portfolio_ids: input.household.linked_portfolio_ids.clone(),
        plan_id: None,
        plan_version: None,
        assumptions_digest: short_digest(
            &serde_json::to_string(&input.household.default_assumptions).unwrap_or_default(),
        ),
        holdings_digest,
        generated_at: Utc::now(),
    };

    HouseholdBalanceSheet {
        manifest,
        scope_label: format!("{} ({:?})", input.household.name, input.entity_view),
        reporting_currency: rep_ccy.clone(),
        data_complete,
        subtotal_label,
        gross_assets,
        liabilities,
        net_worth,
        liquid_assets,
        cash_on_hand,
        marketable_proceeds_before_sale_costs: marketable_total,
        protected_reserves: round_currency(protected_reserves_rep, &rep_ccy),
        card_obligations_set_aside: round_currency(card_set_aside_rep, &rep_ccy),
        goal_earmarks_total: round_currency(goal_earmarks_rep, &rep_ccy),
        available_cash_after_commitments_base_ccy_only: round_currency(
            free_cash_base_only,
            &rep_ccy,
        ),
        available_cash_after_commitments_all_ccy_spot: round_currency(free_cash_all_spot, &rep_ccy),
        investable_assets,
        restricted_wealth,
        illiquid_assets,
        future_commitments_total: round_currency(future_commitments_total, &rep_ccy),
        monthly_debt_service: round_currency(monthly_debt_service, &rep_ccy),
        unknown_value_count,
        stale_item_count,
        risk_modeled_assets: round_currency(risk_modeled_assets, &rep_ccy),
        unmodeled_assets: round_currency(unmodeled_assets, &rep_ccy),
        liquidity_by_currency,
        inclusions,
        exclusions,
        control_checks,
        ambiguous_matches,
        warnings,
        definitions: balance_sheet_definitions(&rep_ccy),
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

// ============================================================================
// 2. Net-Worth History & Non-Overlapping Change Waterfall
// ============================================================================

/// Compute net-worth history across snapshot dates and a non-overlapping change waterfall
/// between the opening and closing snapshots.
#[allow(clippy::too_many_arguments)]
pub fn compute_wealth_history_and_waterfall(
    household: &HouseholdConfigRecord,
    accounts: &[WealthAccountRecord],
    snapshots: &[WealthSnapshotRecord],
    linked_positions: &[LinkedPortfolioItem],
    reserves: &[ReservePolicyRecord],
    goals: &[FinancialGoalRecord],
    cashflows: &[CashflowEntryRecord],
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    reporting_currency: &str,
    entity_view: EntityViewMode,
) -> WealthHistoryResponse {
    let rep_ccy = reporting_currency.trim().to_ascii_uppercase();
    let mut dates: Vec<NaiveDate> = snapshots
        .iter()
        .filter(|s| {
            !s.archived
                && s.as_of_date <= as_of_date
                && !matches!(
                    s.snapshot_scope,
                    SnapshotScope::ConsolidatedAggregate | SnapshotScope::CategoryControlTotal
                )
        })
        .map(|s| s.as_of_date)
        .collect();
    dates.push(as_of_date);
    dates.sort();
    dates.dedup();

    let mut sheets: Vec<(NaiveDate, HouseholdBalanceSheet)> = Vec::with_capacity(dates.len());
    let mut points: Vec<NetWorthHistoryPoint> = Vec::with_capacity(dates.len());

    for d in dates {
        // Use snapshot's own FX table when present for that date, falling back to current FX.
        let date_fx = snapshots
            .iter()
            .rev()
            .find(|s| !s.archived && s.as_of_date == d && !s.fx_rates_per_usd.is_empty())
            .map(|s| &s.fx_rates_per_usd)
            .unwrap_or(fx_per_usd);
        let sheet = compute_household_balance_sheet(&BalanceSheetInput {
            household,
            accounts,
            snapshots,
            linked_positions,
            reserves,
            goals,
            fx_per_usd: date_fx,
            as_of_date: d,
            reporting_currency: &rep_ccy,
            entity_view,
            stale_days_threshold: 30,
        });
        let snap_id = snapshots
            .iter()
            .rev()
            .find(|s| !s.archived && s.as_of_date == d)
            .map(|s| s.snapshot_id.clone());
        points.push(NetWorthHistoryPoint {
            as_of_date: d,
            gross_assets: sheet.gross_assets,
            liabilities: sheet.liabilities,
            net_worth: sheet.net_worth,
            liquid_assets: sheet.liquid_assets,
            unknown_value_count: sheet.unknown_value_count,
            snapshot_id: snap_id,
        });
        sheets.push((d, sheet));
    }

    let latest_sheet = sheets.last().map(|(_, s)| s.clone());
    let latest_waterfall = if sheets.len() >= 2 {
        let (d0, ref open) = sheets[sheets.len() - 2];
        let (d1, ref close) = sheets[sheets.len() - 1];
        Some(reconcile_net_worth_waterfall(
            d0,
            open,
            d1,
            close,
            cashflows,
            fx_per_usd,
            &rep_ccy,
            entity_view,
        ))
    } else {
        None
    };

    let manifest = latest_sheet
        .map(|s| s.manifest)
        .unwrap_or_else(|| WealthRunManifest {
            run_ref: format!("hist_{}", as_of_date.format("%Y%m%d")),
            household_id: household.household_id.clone(),
            as_of_date: as_of_date.format("%Y-%m-%d").to_string(),
            reporting_currency: rep_ccy.clone(),
            entity_view,
            engine_version: nami_core::NAMI_ENGINE_VERSION.to_string(),
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            generated_at: Utc::now(),
            ..Default::default()
        });

    WealthHistoryResponse {
        manifest,
        points,
        latest_waterfall,
        warnings: vec![],
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_net_worth_waterfall(
    start_date: NaiveDate,
    open: &HouseholdBalanceSheet,
    end_date: NaiveDate,
    close: &HouseholdBalanceSheet,
    cashflows: &[CashflowEntryRecord],
    fallback_fx: &IndexMap<String, f64>,
    rep_ccy: &str,
    entity_view: EntityViewMode,
) -> NetWorthChangeWaterfall {
    let mut reasons = Vec::new();
    let total_change = round_currency(close.net_worth - open.net_worth, rep_ccy);

    // 1. External economic flows in (start_date, end_date]
    let period_flows: Vec<CashflowEntryRecord> = cashflows
        .iter()
        .filter(|c| !c.archived && c.date > start_date && c.date <= end_date)
        .cloned()
        .collect();
    let external_flows = if period_flows.is_empty() {
        reasons.push(format!(
            "No classified cashflow records found in ({start_date}, {end_date}]; external flows default to 0 and flow-driven change appears in residual."
        ));
        0.0
    } else {
        let cf_analysis = analyze_cashflows(
            &open.manifest.household_id,
            &period_flows,
            fallback_fx,
            end_date,
            rep_ccy,
            entity_view,
        );
        cf_analysis.months.iter().map(|m| m.economic_saving).sum()
    };

    // 2. Match items by item_id to separate coverage change, market price moves, FX, and debt change
    let open_map: HashMap<&str, &BalanceSheetInclusion> = open
        .inclusions
        .iter()
        .map(|i| (i.item_id.as_str(), i))
        .collect();
    let close_map: HashMap<&str, &BalanceSheetInclusion> = close
        .inclusions
        .iter()
        .map(|i| (i.item_id.as_str(), i))
        .collect();

    let mut market_moves = 0.0_f64;
    let mut fx_effect = 0.0_f64;
    let mut debt_change = 0.0_f64;
    let mut coverage_change = 0.0_f64;

    for (id, c_item) in &close_map {
        let sign = if c_item.is_liability { -1.0 } else { 1.0 };
        let Some(c_rep) = c_item.reporting_value else {
            reasons.push(format!(
                "Closing item '{}' missing valuation; cannot fully attribute.",
                c_item.name
            ));
            continue;
        };
        if let Some(o_item) = open_map.get(id) {
            let Some(o_rep) = o_item.reporting_value else {
                reasons.push(format!(
                    "Opening item '{}' missing valuation; cannot fully attribute.",
                    o_item.name
                ));
                continue;
            };
            let o_fx = fx_rate_between(&o_item.currency, rep_ccy, &open.manifest.fx_rates_per_usd)
                .or_else(|| fx_rate_between(&o_item.currency, rep_ccy, fallback_fx));
            let c_fx = fx_rate_between(&c_item.currency, rep_ccy, &close.manifest.fx_rates_per_usd)
                .or_else(|| fx_rate_between(&c_item.currency, rep_ccy, fallback_fx));

            if let (Some(o_nat), Some(c_nat), Some(f0), Some(f1)) =
                (o_item.native_value, c_item.native_value, o_fx, c_fx)
            {
                let item_fx = sign * c_nat * (f1 - f0);
                fx_effect += item_fx;

                if c_item.is_liability {
                    // Net worth impact of debt change at opening FX (excluding pure cash settlement already in flows)
                    debt_change += sign * (c_nat - o_nat) * f0;
                } else if matches!(
                    c_item.account_kind,
                    WealthAccountKind::Equity
                        | WealthAccountKind::BrokerageInvestment
                        | WealthAccountKind::MutualFundPer10k
                        | WealthAccountKind::DigitalAsset
                        | WealthAccountKind::Property
                ) {
                    market_moves += (c_nat - o_nat) * f0;
                }
            } else {
                let _ = (c_rep, o_rep);
            }
        } else {
            // Item present only at closing -> source coverage addition
            coverage_change += sign * c_rep;
        }
    }

    for (id, o_item) in &open_map {
        if !close_map.contains_key(id) {
            if let Some(o_rep) = o_item.reporting_value {
                let sign = if o_item.is_liability { -1.0 } else { 1.0 };
                coverage_change -= sign * o_rep;
            }
        }
    }

    let external_flows = round_currency(external_flows, rep_ccy);
    let market_moves = round_currency(market_moves, rep_ccy);
    let fx_effect = round_currency(fx_effect, rep_ccy);
    let debt_principal_change = round_currency(debt_change, rep_ccy);
    let coverage_change = round_currency(coverage_change, rep_ccy);
    let unexplained_residual = round_currency(
        total_change
            - (external_flows + market_moves + fx_effect + debt_principal_change + coverage_change),
        rep_ccy,
    );
    if unexplained_residual.abs() > 1.0 && reasons.is_empty() {
        reasons.push(
            "Residual reflects timing differences between cashflows, intra-period trades, or valuation basis changes.".into(),
        );
    }

    NetWorthChangeWaterfall {
        start_date,
        end_date,
        reporting_currency: rep_ccy.to_string(),
        opening_net_worth: open.net_worth,
        closing_net_worth: close.net_worth,
        total_change,
        external_flows,
        market_moves,
        fx_effect,
        debt_principal_change,
        coverage_change,
        unexplained_residual,
        attribution_complete: reasons.is_empty() && unexplained_residual.abs() <= 1.0,
        insufficient_attribution_reasons: reasons,
    }
}

// ============================================================================
// 3. Cash Flow Accounting & Liquidity Runway
// ============================================================================

/// Analyze cash flows cleanly across HouseholdOnly, BusinessOnly, or Combined views,
/// preventing card double-counting, internal transfer inflation, and summary/itemized stacking.
pub fn analyze_cashflows(
    household_id: &str,
    entries: &[CashflowEntryRecord],
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    reporting_currency: &str,
    entity_view: EntityViewMode,
) -> CashflowAnalysisResult {
    let rep_ccy = reporting_currency.trim().to_ascii_uppercase();
    let mut warnings: Vec<String> = Vec::new();
    let mut review_queue_entry_ids: Vec<String> = Vec::new();

    // Group active entries <= as_of_date by YYYY-MM
    let mut by_month: BTreeMap<String, Vec<&CashflowEntryRecord>> = BTreeMap::new();
    for entry in entries {
        if entry.archived || entry.review_status == ReviewStatus::Excluded {
            continue;
        }
        if entry.date > as_of_date {
            continue;
        }
        if entry.review_status == ReviewStatus::NeedsReview {
            review_queue_entry_ids.push(entry.entry_id.clone());
        }
        let month_key = entry
            .period_month
            .clone()
            .filter(|s| s.len() >= 7)
            .unwrap_or_else(|| entry.date.format("%Y-%m").to_string());
        by_month.entry(month_key).or_default().push(entry);
    }

    let mut months_out: Vec<CashflowMonthlySummary> = Vec::with_capacity(by_month.len());
    let mut cat_actual: IndexMap<String, f64> = IndexMap::new();
    let mut cat_norm: IndexMap<String, f64> = IndexMap::new();

    for (month, month_entries) in by_month {
        let has_itemized = month_entries.iter().any(|e| !e.is_summary_row);
        let mut ignored_summaries = 0_usize;
        let mut month_warnings = Vec::new();

        let mut income = 0.0_f64;
        let mut actual_spending = 0.0_f64;
        let mut normalized_spending = 0.0_f64;
        let mut essential_spending = 0.0_f64;
        let mut discretionary_spending = 0.0_f64;
        let mut loan_interest = 0.0_f64;
        let mut loan_principal = 0.0_f64;
        let mut card_purchases = 0.0_f64;
        let mut card_settlements = 0.0_f64;
        let mut internal_transfers = 0.0_f64;
        let mut transfer_fees = 0.0_f64;
        let mut reimbursements = 0.0_f64;
        let mut exceptional_costs = 0.0_f64;
        let mut biz_gross_rev = 0.0_f64;
        let mut biz_exp = 0.0_f64;
        let mut biz_tax = 0.0_f64;
        let mut owner_dist = 0.0_f64;
        let mut liquid_cash_movement = 0.0_f64;

        for entry in month_entries {
            if has_itemized && entry.is_summary_row {
                ignored_summaries += 1;
                continue;
            }
            let rate = match entry.fx_rate_at_tx.filter(|r| {
                r.is_finite() && *r > 0.0 && entry.currency.eq_ignore_ascii_case(&rep_ccy)
            }) {
                Some(r) => r,
                None => match fx_rate_between(&entry.currency, &rep_ccy, fx_per_usd) {
                    Some(r) => r,
                    None => {
                        month_warnings.push(format!(
                            "Missing FX rate {} -> {} for cashflow '{}'; skipped from totals.",
                            entry.currency, rep_ccy, entry.entry_id
                        ));
                        continue;
                    }
                },
            };

            // Expand splits when present; otherwise evaluate entry itself
            let parts: Vec<(EntityScope, CashflowKind, f64, String, bool)> =
                if !entry.splits.is_empty() {
                    entry
                        .splits
                        .iter()
                        .map(|s| {
                            (
                                s.entity_scope,
                                s.kind,
                                s.amount.abs() * rate,
                                s.category.clone(),
                                entry.essential,
                            )
                        })
                        .collect()
                } else {
                    vec![(
                        entry.entity_scope,
                        entry.kind,
                        entry.amount.abs() * rate,
                        if entry.category.trim().is_empty() {
                            format!("{:?}", entry.kind)
                        } else {
                            entry.category.clone()
                        },
                        entry.essential,
                    )]
                };

            let fee_rep = entry.fee_amount.abs() * rate;

            for (scope, kind, amt, cat, is_essential) in parts {
                // Business metrics always tracked for BusinessOnly / Combined
                match kind {
                    CashflowKind::GrossBusinessRevenue => {
                        biz_gross_rev += amt;
                        if matches!(
                            entity_view,
                            EntityViewMode::BusinessOnly | EntityViewMode::Combined
                        ) {
                            liquid_cash_movement += amt;
                        }
                        continue;
                    }
                    CashflowKind::BusinessExpense => {
                        biz_exp += amt;
                        if matches!(
                            entity_view,
                            EntityViewMode::BusinessOnly | EntityViewMode::Combined
                        ) {
                            liquid_cash_movement -= amt;
                        }
                        continue;
                    }
                    CashflowKind::BusinessTax => {
                        biz_tax += amt;
                        if matches!(
                            entity_view,
                            EntityViewMode::BusinessOnly | EntityViewMode::Combined
                        ) {
                            liquid_cash_movement -= amt;
                        }
                        continue;
                    }
                    CashflowKind::OwnerDistribution => {
                        owner_dist += amt;
                        match entity_view {
                            EntityViewMode::HouseholdOnly => {
                                income += amt;
                                liquid_cash_movement += amt;
                            }
                            EntityViewMode::BusinessOnly => {
                                liquid_cash_movement -= amt;
                            }
                            EntityViewMode::Combined => {
                                // Eliminated in consolidated view so business profit + distribution never double
                                internal_transfers += amt;
                            }
                        }
                        continue;
                    }
                    _ => {}
                }

                if !entity_view.matches(scope) {
                    continue;
                }

                match kind {
                    CashflowKind::TakeHomeIncome => {
                        income += amt;
                        liquid_cash_movement += amt;
                    }
                    CashflowKind::Expense => {
                        actual_spending += amt;
                        normalized_spending += amt;
                        if is_essential {
                            essential_spending += amt;
                        } else {
                            discretionary_spending += amt;
                        }
                        liquid_cash_movement -= amt;
                        *cat_actual.entry(cat.clone()).or_insert(0.0) += amt;
                        *cat_norm.entry(cat).or_insert(0.0) += amt;
                    }
                    CashflowKind::CardPurchase => {
                        // Counted as consumption spending ONCE; creates card liability until settled
                        actual_spending += amt;
                        normalized_spending += amt;
                        card_purchases += amt;
                        if is_essential {
                            essential_spending += amt;
                        } else {
                            discretionary_spending += amt;
                        }
                        *cat_actual.entry(cat.clone()).or_insert(0.0) += amt;
                        *cat_norm.entry(cat).or_insert(0.0) += amt;
                    }
                    CashflowKind::CardSettlement => {
                        // Settles card liability: reduces liquid bank cash and reduces card debt; NOT an expense
                        card_settlements += amt;
                        liquid_cash_movement -= amt;
                    }
                    CashflowKind::InternalTransfer | CashflowKind::FxTransfer => {
                        internal_transfers += amt;
                        if fee_rep > 0.0 {
                            transfer_fees += fee_rep;
                            actual_spending += fee_rep;
                            normalized_spending += fee_rep;
                            liquid_cash_movement -= fee_rep;
                        }
                    }
                    CashflowKind::LoanInterest => {
                        loan_interest += amt;
                        actual_spending += amt;
                        normalized_spending += amt;
                        essential_spending += amt;
                        liquid_cash_movement -= amt;
                        *cat_actual.entry(cat.clone()).or_insert(0.0) += amt;
                        *cat_norm.entry(cat).or_insert(0.0) += amt;
                    }
                    CashflowKind::LoanPrincipal => {
                        // Debt principal reduction is financing, NOT consumption spending
                        loan_principal += amt;
                        liquid_cash_movement -= amt;
                    }
                    CashflowKind::InvestmentBuy => {
                        liquid_cash_movement -= amt + fee_rep;
                        if fee_rep > 0.0 {
                            transfer_fees += fee_rep;
                            actual_spending += fee_rep;
                            normalized_spending += fee_rep;
                        }
                    }
                    CashflowKind::InvestmentSell => {
                        liquid_cash_movement += (amt - fee_rep).max(0.0);
                        if fee_rep > 0.0 {
                            transfer_fees += fee_rep;
                            actual_spending += fee_rep;
                            normalized_spending += fee_rep;
                        }
                    }
                    CashflowKind::Reimbursement => {
                        reimbursements += amt;
                        actual_spending = (actual_spending - amt).max(0.0);
                        normalized_spending = (normalized_spending - amt).max(0.0);
                        liquid_cash_movement += amt;
                    }
                    CashflowKind::ExceptionalCost => {
                        exceptional_costs += amt;
                        actual_spending += amt;
                        discretionary_spending += amt;
                        liquid_cash_movement -= amt;
                        *cat_actual.entry(cat).or_insert(0.0) += amt;
                    }
                    CashflowKind::TaxPayment | CashflowKind::Fee => {
                        actual_spending += amt;
                        normalized_spending += amt;
                        essential_spending += amt;
                        liquid_cash_movement -= amt;
                        *cat_actual.entry(cat.clone()).or_insert(0.0) += amt;
                        *cat_norm.entry(cat).or_insert(0.0) += amt;
                    }
                    CashflowKind::GrossBusinessRevenue
                    | CashflowKind::BusinessExpense
                    | CashflowKind::BusinessTax
                    | CashflowKind::OwnerDistribution => {}
                }
            }
        }

        let biz_net_profit = biz_gross_rev - biz_exp - biz_tax;
        let effective_income = match entity_view {
            EntityViewMode::HouseholdOnly => income,
            EntityViewMode::BusinessOnly => biz_net_profit.max(0.0),
            EntityViewMode::Combined => income + biz_net_profit,
        };
        let economic_saving = effective_income - actual_spending;
        let (saving_rate, denom_label) = if effective_income > 1e-6 {
            let label = match entity_view {
                EntityViewMode::HouseholdOnly => {
                    "Take-home household income + owner distributions (excludes gross business sales)"
                }
                EntityViewMode::BusinessOnly => "Business net profit after expenses and taxes",
                EntityViewMode::Combined => {
                    "Combined household take-home income + business net profit (internal distributions eliminated)"
                }
            };
            (Some(economic_saving / effective_income), label.to_string())
        } else {
            (
                None,
                "Non-positive income denominator; saving rate undefined".to_string(),
            )
        };

        let detail_status = if has_itemized {
            if ignored_summaries > 0 {
                month_warnings.push(format!(
                    "Ignored {ignored_summaries} overlapping monthly summary row(s) because itemized transactions exist for {month}."
                ));
            }
            "itemized_transactions".to_string()
        } else {
            month_warnings.push(format!(
                "No itemized transaction detail for {month}; using monthly category summaries only."
            ));
            "summary_only_no_itemized_detail".to_string()
        };

        months_out.push(CashflowMonthlySummary {
            month,
            currency: rep_ccy.clone(),
            income: round_currency(effective_income, &rep_ccy),
            actual_spending: round_currency(actual_spending, &rep_ccy),
            normalized_spending: round_currency(normalized_spending, &rep_ccy),
            essential_spending: round_currency(essential_spending, &rep_ccy),
            discretionary_spending: round_currency(discretionary_spending, &rep_ccy),
            loan_interest_expense: round_currency(loan_interest, &rep_ccy),
            loan_principal_paid: round_currency(loan_principal, &rep_ccy),
            card_purchases: round_currency(card_purchases, &rep_ccy),
            card_settlements: round_currency(card_settlements, &rep_ccy),
            closing_card_debt_delta: round_currency(card_purchases - card_settlements, &rep_ccy),
            internal_transfers_eliminated: round_currency(internal_transfers, &rep_ccy),
            transfer_fees: round_currency(transfer_fees, &rep_ccy),
            reimbursements_offset: round_currency(reimbursements, &rep_ccy),
            exceptional_costs: round_currency(exceptional_costs, &rep_ccy),
            business_gross_revenue: round_currency(biz_gross_rev, &rep_ccy),
            business_expenses: round_currency(biz_exp, &rep_ccy),
            business_taxes: round_currency(biz_tax, &rep_ccy),
            business_net_profit: round_currency(biz_net_profit, &rep_ccy),
            owner_distributions: round_currency(owner_dist, &rep_ccy),
            economic_saving: round_currency(economic_saving, &rep_ccy),
            liquid_cash_movement: round_currency(liquid_cash_movement, &rep_ccy),
            saving_rate,
            saving_rate_denominator: denom_label,
            data_detail_status: detail_status,
            summary_rows_ignored_due_to_itemized: ignored_summaries,
            warnings: month_warnings,
        });
    }

    let n = months_out.len() as f64;
    let (avg_inc, avg_act, avg_norm, avg_ess, avg_sav, overall_sr) = if n > 0.0 {
        let sum_inc: f64 = months_out.iter().map(|m| m.income).sum();
        let sum_act: f64 = months_out.iter().map(|m| m.actual_spending).sum();
        let sum_norm: f64 = months_out.iter().map(|m| m.normalized_spending).sum();
        let sum_ess: f64 = months_out.iter().map(|m| m.essential_spending).sum();
        let sum_sav: f64 = months_out.iter().map(|m| m.economic_saving).sum();
        let sr = if sum_inc > 1e-6 {
            Some(sum_sav / sum_inc)
        } else {
            None
        };
        (
            round_currency(sum_inc / n, &rep_ccy),
            round_currency(sum_act / n, &rep_ccy),
            round_currency(sum_norm / n, &rep_ccy),
            round_currency(sum_ess / n, &rep_ccy),
            round_currency(sum_sav / n, &rep_ccy),
            sr,
        )
    } else {
        warnings.push("No classified cashflow history recorded yet.".into());
        (0.0, 0.0, 0.0, 0.0, 0.0, None)
    };

    for v in cat_actual.values_mut() {
        *v = round_currency(*v, &rep_ccy);
    }
    for v in cat_norm.values_mut() {
        *v = round_currency(*v, &rep_ccy);
    }

    let definitions = vec![
        MeasureDefinition {
            key: "economic_saving".into(),
            label: "Economic saving".into(),
            formula: "Effective income - Actual consumption spending (card purchases counted once; settlements & debt principal excluded from consumption)".into(),
            period_or_basis: format!("Monthly in {rep_ccy}"),
        },
        MeasureDefinition {
            key: "liquid_cash_movement".into(),
            label: "Liquid cash movement".into(),
            formula: "Net bank/cash flow including card settlements, loan principal, and investment buys/sells".into(),
            period_or_basis: format!("Monthly in {rep_ccy}"),
        },
        MeasureDefinition {
            key: "normalized_spending".into(),
            label: "Normalized spending".into(),
            formula: "Actual spending excluding flagged exceptional one-off costs and net of reimbursements".into(),
            period_or_basis: format!("Monthly in {rep_ccy}"),
        },
    ];

    CashflowAnalysisResult {
        manifest: WealthRunManifest {
            run_ref: format!("cf_{}", as_of_date.format("%Y%m%d")),
            household_id: household_id.to_string(),
            as_of_date: as_of_date.format("%Y-%m-%d").to_string(),
            reporting_currency: rep_ccy.clone(),
            entity_view,
            engine_version: nami_core::NAMI_ENGINE_VERSION.to_string(),
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            fx_rates_per_usd: fx_per_usd.clone(),
            generated_at: Utc::now(),
            ..Default::default()
        },
        entity_view,
        reporting_currency: rep_ccy,
        months: months_out,
        average_monthly_income: avg_inc,
        average_actual_spending: avg_act,
        average_normalized_spending: avg_norm,
        average_essential_spending: avg_ess,
        average_saving: avg_sav,
        overall_saving_rate: overall_sr,
        category_totals_actual: cat_actual,
        category_totals_normalized: cat_norm,
        review_queue_count: review_queue_entry_ids.len(),
        review_queue_entry_ids,
        warnings,
        definitions,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

/// Compute dual liquidity runway (income-stop essential coverage vs projected forward cash calendar).
#[allow(clippy::too_many_arguments)]
pub fn compute_liquidity_runway(
    balance_sheet: &HouseholdBalanceSheet,
    cashflow_analysis: &CashflowAnalysisResult,
    commitments: &[RecurringCommitmentRecord],
    plan: Option<&WealthPlanRecord>,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    horizon_months: u32,
) -> LiquidityRunwayResult {
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let horizon = horizon_months.clamp(1, 120);
    let mut warnings = Vec::new();

    // Essential monthly burn: prefer explicit plan essential expenses, else cashflow history, else recurring essential commitments
    let plan_essential: f64 = plan
        .map(|p| {
            p.monthly_essential_expense_by_currency
                .iter()
                .filter_map(|(c, amt)| fx_rate_between(c, &rep_ccy, fx_per_usd).map(|r| amt * r))
                .sum()
        })
        .unwrap_or(0.0);
    let commitment_essential: f64 = commitments
        .iter()
        .filter(|c| !c.archived && c.essential && is_outflow_kind(c.kind))
        .filter_map(|c| {
            let monthly = cadence_to_monthly(c.amount, c.cadence);
            fx_rate_between(&c.currency, &rep_ccy, fx_per_usd).map(|r| monthly * r)
        })
        .sum();
    let history_essential = if !cashflow_analysis.months.is_empty() {
        Some(cashflow_analysis.average_essential_spending)
    } else {
        None
    };

    let monthly_essential_burn = if plan_essential > 0.0 {
        Some(round_currency(
            plan_essential + balance_sheet.monthly_debt_service,
            &rep_ccy,
        ))
    } else if commitment_essential > 0.0 {
        Some(round_currency(
            commitment_essential + balance_sheet.monthly_debt_service,
            &rep_ccy,
        ))
    } else {
        history_essential.map(|h| round_currency(h + balance_sheet.monthly_debt_service, &rep_ccy))
    };

    let available_cash = balance_sheet.available_cash_after_commitments_all_ccy_spot;
    let (income_stop_months, income_stop_status, income_stop_explanation) =
        match monthly_essential_burn {
            None => (
                None,
                "insufficient_history".to_string(),
                "No essential expense history, plan budget, or recurring bills available to estimate income-stop runway.".to_string(),
            ),
            Some(burn) if burn <= 1e-6 => (
                None,
                "nonpositive_burn".to_string(),
                "Monthly essential burn is zero or non-positive; runway is not a finite burn-down ratio.".to_string(),
            ),
            Some(burn) => {
                if available_cash <= 0.0 {
                    (
                        Some(0.0),
                        "immediate_deficit".to_string(),
                        format!(
                            "Available cash after reserves and card obligations ({available_cash:.0} {rep_ccy}) is already at or below zero against {burn:.0} {rep_ccy}/month essential burn."
                        ),
                    )
                } else {
                    let m = (available_cash / burn * 10.0).round() / 10.0;
                    (
                        Some(m),
                        "covered".to_string(),
                        format!(
                            "Available cash ({available_cash:.0} {rep_ccy}) covers approximately {m:.1} months of essential expenses ({burn:.0} {rep_ccy}/month) assuming income stops today, before touching protected reserves ({:.0} {rep_ccy}).",
                            balance_sheet.protected_reserves
                        ),
                    )
                }
            }
        };

    // Build dated forward cash calendar under the selected income path
    let mut cash_by_ccy: BTreeMap<String, f64> = BTreeMap::new();
    for row in &balance_sheet.liquidity_by_currency {
        cash_by_ccy.insert(row.currency.clone(), row.free_cash_native);
    }
    cash_by_ccy.entry(rep_ccy.clone()).or_insert(0.0);

    let mut calendar = Vec::new();
    let mut first_deficit_date: Option<NaiveDate> = None;
    let mut first_deficit_amount: Option<f64> = None;
    let mut first_deficit_currency: Option<String> = None;

    // Check immediate day-0 deficit in any currency
    for (ccy, bal) in &cash_by_ccy {
        if *bal < -1e-6 && first_deficit_date.is_none() {
            first_deficit_date = Some(as_of_date);
            first_deficit_amount = Some(round_currency(bal.abs(), ccy));
            first_deficit_currency = Some(ccy.clone());
        }
    }

    for step in 1..=horizon {
        let month_date = add_months(as_of_date, step);
        // Apply plan recurring monthly flows if available, else commitments, else cashflow averages
        let mut month_in_by_ccy: BTreeMap<String, f64> = BTreeMap::new();
        let mut month_out_by_ccy: BTreeMap<String, f64> = BTreeMap::new();

        if let Some(p) = plan {
            for (c, amt) in &p.monthly_income_by_currency {
                *month_in_by_ccy.entry(c.to_ascii_uppercase()).or_insert(0.0) += *amt;
            }
            for (c, amt) in &p.monthly_business_distribution_by_currency {
                *month_in_by_ccy.entry(c.to_ascii_uppercase()).or_insert(0.0) += *amt;
            }
            for (c, amt) in &p.monthly_essential_expense_by_currency {
                *month_out_by_ccy
                    .entry(c.to_ascii_uppercase())
                    .or_insert(0.0) += *amt;
            }
            for (c, amt) in &p.monthly_discretionary_expense_by_currency {
                *month_out_by_ccy
                    .entry(c.to_ascii_uppercase())
                    .or_insert(0.0) += *amt;
            }
            for ev in &p.events {
                if ev.date.year() == month_date.year() && ev.date.month() == month_date.month() {
                    let c = ev.currency.to_ascii_uppercase();
                    match ev.kind {
                        TimelineEventKind::OneOffExpense
                        | TimelineEventKind::GoalInstallment
                        | TimelineEventKind::TaxPayment => {
                            *month_out_by_ccy.entry(c).or_insert(0.0) += ev.amount.abs();
                        }
                        TimelineEventKind::OneOffInflow | TimelineEventKind::Bonus => {
                            *month_in_by_ccy.entry(c).or_insert(0.0) += ev.amount.abs();
                        }
                        _ => {}
                    }
                }
            }
        } else if !commitments.is_empty() {
            for c in commitments.iter().filter(|c| !c.archived) {
                if month_date < c.start_date || c.end_date.is_some_and(|e| month_date > e) {
                    continue;
                }
                if !commitment_fires_in_month(c, month_date) {
                    continue;
                }
                let ccy = c.currency.to_ascii_uppercase();
                if is_inflow_kind(c.kind) {
                    *month_in_by_ccy.entry(ccy).or_insert(0.0) += c.amount.abs();
                } else if is_outflow_kind(c.kind) {
                    *month_out_by_ccy.entry(ccy).or_insert(0.0) += c.amount.abs();
                }
            }
        } else if !cashflow_analysis.months.is_empty() {
            *month_in_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) +=
                cashflow_analysis.average_monthly_income;
            *month_out_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) +=
                cashflow_analysis.average_actual_spending;
        }

        if balance_sheet.monthly_debt_service > 0.0 {
            *month_out_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) +=
                balance_sheet.monthly_debt_service;
        }

        let mut currencies: HashSet<String> = cash_by_ccy.keys().cloned().collect();
        currencies.extend(month_in_by_ccy.keys().cloned());
        currencies.extend(month_out_by_ccy.keys().cloned());
        let mut sorted_ccys: Vec<String> = currencies.into_iter().collect();
        sorted_ccys.sort();

        for ccy in sorted_ccys {
            let inflow = *month_in_by_ccy.get(&ccy).unwrap_or(&0.0);
            let outflow = *month_out_by_ccy.get(&ccy).unwrap_or(&0.0);
            let bal = cash_by_ccy.entry(ccy.clone()).or_insert(0.0);
            *bal = round_currency(*bal + inflow - outflow, &ccy);
            let breached = *bal < -1e-6;
            if breached && first_deficit_date.is_none() {
                first_deficit_date = Some(month_date);
                first_deficit_amount = Some(round_currency(bal.abs(), &ccy));
                first_deficit_currency = Some(ccy.clone());
            }
            let end_rep = fx_rate_between(&ccy, &rep_ccy, fx_per_usd)
                .map(|r| round_currency(*bal * r, &rep_ccy))
                .unwrap_or(0.0);
            if step <= 24 || breached {
                calendar.push(ForwardCashCalendarEntry {
                    date: month_date,
                    label: format!("{} ({ccy})", month_date.format("%Y-%m")),
                    currency: ccy.clone(),
                    inflow: round_currency(inflow, &ccy),
                    outflow: round_currency(outflow, &ccy),
                    ending_cash_native: *bal,
                    ending_cash_reporting: end_rep,
                    buffer_breached: breached,
                });
            }
        }
    }

    let (proj_status, proj_expl) = if let (Some(d), Some(amt), Some(ccy)) = (
        first_deficit_date,
        first_deficit_amount,
        first_deficit_currency.as_deref(),
    ) {
        (
            "deficit_projected".to_string(),
            format!("First projected cash buffer shortfall occurs on {d} for {amt:.2} {ccy}."),
        )
    } else if plan.is_none() && commitments.is_empty() && cashflow_analysis.months.is_empty() {
        warnings.push("No income/expense path configured; forward cash calendar reflects opening balances only.".into());
        (
            "no_path_configured".to_string(),
            "No forward income or scheduled outflow path configured; add recurring commitments or a plan to test cash depletion.".to_string(),
        )
    } else {
        (
            "no_shortfall_within_horizon".to_string(),
            format!(
                "No cash shortfall projected within the {horizon}-month horizon under current income, bills, and reserve settings."
            ),
        )
    };

    LiquidityRunwayResult {
        manifest: balance_sheet.manifest.clone(),
        reporting_currency: rep_ccy,
        horizon_months: horizon,
        available_cash_reporting: available_cash,
        protected_reserves_reporting: balance_sheet.protected_reserves,
        monthly_essential_burn,
        income_stop_runway_months: income_stop_months,
        income_stop_status,
        income_stop_explanation,
        projected_path_first_deficit_date: first_deficit_date,
        projected_path_first_deficit_amount: first_deficit_amount,
        projected_path_first_deficit_currency: first_deficit_currency,
        projected_path_status: proj_status,
        projected_path_explanation: proj_expl,
        forward_calendar: calendar,
        liquidity_by_currency: balance_sheet.liquidity_by_currency.clone(),
        warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

fn is_inflow_kind(kind: CashflowKind) -> bool {
    matches!(
        kind,
        CashflowKind::TakeHomeIncome
            | CashflowKind::OwnerDistribution
            | CashflowKind::Reimbursement
    )
}

fn is_outflow_kind(kind: CashflowKind) -> bool {
    matches!(
        kind,
        CashflowKind::Expense
            | CashflowKind::CardPurchase
            | CashflowKind::LoanInterest
            | CashflowKind::LoanPrincipal
            | CashflowKind::TaxPayment
            | CashflowKind::Fee
            | CashflowKind::ExceptionalCost
    )
}

fn cadence_to_monthly(amount: f64, cadence: RecurrenceCadence) -> f64 {
    match cadence {
        RecurrenceCadence::Monthly => amount.abs(),
        RecurrenceCadence::Quarterly => amount.abs() / 3.0,
        RecurrenceCadence::Semiannual => amount.abs() / 6.0,
        RecurrenceCadence::Annual => amount.abs() / 12.0,
        RecurrenceCadence::OneOff => 0.0,
    }
}

fn commitment_fires_in_month(c: &RecurringCommitmentRecord, d: NaiveDate) -> bool {
    let diff = months_between(c.start_date, d);
    match c.cadence {
        RecurrenceCadence::Monthly => true,
        RecurrenceCadence::Quarterly => diff.is_multiple_of(3),
        RecurrenceCadence::Semiannual => diff.is_multiple_of(6),
        RecurrenceCadence::Annual => diff.is_multiple_of(12),
        RecurrenceCadence::OneOff => {
            c.start_date.year() == d.year() && c.start_date.month() == d.month()
        }
    }
}

// ============================================================================
// 4. Single-Allocation Financial Goal Engine & Plan Comparison
// ============================================================================

/// Evaluate simultaneous goals, allocating every available currency unit AT MOST ONCE
/// across explicit earmarks and priority order, honoring FX locks and restricted access dates.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_goals(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    assumptions: &PlanningAssumptions,
    plan: Option<&WealthPlanRecord>,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
) -> GoalPortfolioSummary {
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let mut warnings = Vec::new();
    let mut conflicts = Vec::new();

    if !balance_sheet.data_complete {
        warnings.push(
            "Balance sheet has unknown or unpriced items; funding figures reflect known subtotals only and cannot certify full funding.".into(),
        );
    }

    // Build available pool per currency (excluding protected reserves & card set-asides,
    // INCLUDING goal-earmarked cash since this engine performs the authoritative allocation once).
    let mut liquid_pool_by_ccy: BTreeMap<String, f64> = BTreeMap::new();
    let mut account_remaining: HashMap<String, (String, f64)> = HashMap::new();
    for row in &balance_sheet.liquidity_by_currency {
        let allocatable = (row.immediate_cash_native + row.near_cash_native
            - row.protected_reserves_native
            - row.card_settlement_set_aside_native)
            .max(0.0);
        liquid_pool_by_ccy.insert(row.currency.clone(), allocatable);
    }
    for inc in &balance_sheet.inclusions {
        if !inc.is_liability {
            if let Some(nv) = inc.native_value {
                if matches!(
                    inc.liquidity_tier,
                    WealthLiquidityTier::ImmediateCash
                        | WealthLiquidityTier::NearCash
                        | WealthLiquidityTier::Marketable
                ) {
                    account_remaining
                        .insert(inc.item_id.clone(), (inc.currency.clone(), nv.max(0.0)));
                }
            }
        }
    }

    // Sort active goals by effective priority (with optional plan overrides)
    let mut active_goals: Vec<&FinancialGoalRecord> =
        goals.iter().filter(|g| !g.archived).collect();
    active_goals.sort_by_key(|g| {
        let prio = plan
            .and_then(|p| p.goal_priority_overrides.get(&g.goal_id).copied())
            .unwrap_or(g.priority);
        (prio, g.deadline_date, g.goal_id.clone())
    });

    // Pass 1: Claim explicit reserved allocations FIRST so reserved accounts/amounts
    // are strictly bound to their target goal and NEVER double-allocated to another goal.
    let mut allocated_by_goal: HashMap<String, f64> = HashMap::new();
    for g in &active_goals {
        let ccy = g.currency.to_ascii_uppercase();
        let mut claimed = 0.0_f64;
        if let Some(ov) = g.reserved_amount_override.filter(|v| *v > 0.0) {
            let pool = liquid_pool_by_ccy.entry(ccy.clone()).or_insert(0.0);
            let take = ov.min(*pool);
            *pool = (*pool - take).max(0.0);
            claimed += take;
            if take + 1e-6 < ov {
                conflicts.push(format!(
                    "Goal '{}' requested reserved amount {:.2} {ccy}, but only {:.2} {ccy} remained unallocated.",
                    g.name, ov, take
                ));
            }
        } else if !g.reserved_account_ids.is_empty() {
            for aid in &g.reserved_account_ids {
                if let Some((acc_ccy, rem)) = account_remaining.get_mut(aid) {
                    if *acc_ccy == ccy && *rem > 0.0 {
                        let pool = liquid_pool_by_ccy.entry(ccy.clone()).or_insert(0.0);
                        let take = (*rem).min(*pool).min(g.target_amount.max(0.0) - claimed);
                        let take = take.max(0.0);
                        *rem -= take;
                        *pool = (*pool - take).max(0.0);
                        claimed += take;
                    } else if *acc_ccy == ccy && *rem <= 0.0 {
                        conflicts.push(format!(
                            "Reserved account '{aid}' for goal '{}' was already allocated to a higher-priority goal.",
                            g.name
                        ));
                    }
                }
            }
        }
        allocated_by_goal.insert(g.goal_id.clone(), claimed);
    }

    // Pass 2: Allocate remaining unallocated pool in priority order
    let mut assessments = Vec::with_capacity(active_goals.len());
    let mut total_alloc_rep = 0.0_f64;
    let mut total_uncovered_rep = 0.0_f64;
    let spread_factor = 1.0 - (assumptions.fx_conversion_spread_bps.clamp(0.0, 500.0) / 10_000.0);

    for g in &active_goals {
        let ccy = g.currency.to_ascii_uppercase();
        let prio = plan
            .and_then(|p| p.goal_priority_overrides.get(&g.goal_id).copied())
            .unwrap_or(g.priority);
        let months = g
            .deadline_date
            .map(|d| months_between(as_of_date, d))
            .unwrap_or(0);
        let infl_rate = g
            .inflation_rate_override
            .unwrap_or(assumptions.annual_inflation_rate);
        let infl_target = if g.inflation_indexed && months > 0 {
            round_currency(
                g.target_amount * (1.0 + infl_rate).powf(f64::from(months) / 12.0),
                &ccy,
            )
        } else {
            round_currency(g.target_amount, &ccy)
        };

        let mut allocated = *allocated_by_goal.get(&g.goal_id).unwrap_or(&0.0);
        let mut fx_mismatch = false;
        let mut fx_mismatch_detail: Option<String> = None;
        let mut funding_constraints: Vec<String> = Vec::new();

        // Only draw from unallocated general pool if goal did NOT explicitly lock itself solely
        // to specific reserved accounts or if still short
        let still_needed = (infl_target - allocated).max(0.0);
        if still_needed > 1e-6
            && g.reserved_account_ids.is_empty()
            && g.reserved_amount_override.is_none()
        {
            // Native currency first
            let native_pool = liquid_pool_by_ccy.entry(ccy.clone()).or_insert(0.0);
            let take_native = still_needed.min(*native_pool);
            *native_pool = (*native_pool - take_native).max(0.0);
            allocated += take_native;

            // Optional cross-currency conversion ONLY if explicitly permitted
            let rem_need = (infl_target - allocated).max(0.0);
            if rem_need > 1e-6 && g.contribution_rule.allow_fx_conversion {
                let other_ccys: Vec<String> = liquid_pool_by_ccy
                    .keys()
                    .filter(|k| *k != &ccy)
                    .cloned()
                    .collect();
                let mut left = rem_need;
                for other in other_ccys {
                    if left <= 1e-6 {
                        break;
                    }
                    let Some(rate) = fx_rate_between(&other, &ccy, fx_per_usd) else {
                        continue;
                    };
                    let pool = liquid_pool_by_ccy.get_mut(&other).unwrap();
                    if *pool <= 1e-6 {
                        continue;
                    }
                    let available_in_goal_ccy = *pool * rate * spread_factor;
                    let take_goal_ccy = left.min(available_in_goal_ccy);
                    let used_other = take_goal_ccy / (rate * spread_factor);
                    *pool = (*pool - used_other).max(0.0);
                    allocated += take_goal_ccy;
                    left -= take_goal_ccy;
                    fx_mismatch = true;
                    fx_mismatch_detail =
                        Some(format!("Uses FX conversion from {other} into {ccy}."));
                }
            }
        }

        // Check restricted assets eligibility after deadline
        if let Some(access_after) = g.allow_restricted_assets_after {
            if let Some(dl) = g.deadline_date {
                if access_after > dl {
                    funding_constraints.push(format!(
                        "Restricted assets unlock on {access_after}, after goal deadline {dl}; excluded from funding."
                    ));
                }
            }
        }

        allocated = round_currency(allocated, &ccy);
        let native_cov_pct = if infl_target > 1e-6 {
            ((allocated / infl_target) * 100.0).clamp(0.0, 100.0)
        } else {
            100.0
        };
        let gap_today_native = round_currency((infl_target - allocated).max(0.0), &ccy);
        let fx_to_rep = fx_rate_between(&ccy, &rep_ccy, fx_per_usd);
        let alloc_rep = fx_to_rep
            .map(|r| round_currency(allocated * r, &rep_ccy))
            .unwrap_or(0.0);
        let gap_today_rep = fx_to_rep.map(|r| round_currency(gap_today_native * r, &rep_ccy));

        // Expected return for goal compounding (default 0.0 when unset for cash/near-term goals)
        let r_annual = g.contribution_rule.expected_annual_return.unwrap_or(0.0);
        let r_monthly = if r_annual.abs() <= 1e-12 {
            0.0
        } else {
            (1.0 + r_annual).powf(1.0 / 12.0) - 1.0
        };

        let planned_monthly = plan
            .and_then(|p| p.goal_contribution_overrides.get(&g.goal_id).copied())
            .unwrap_or(g.contribution_rule.monthly_amount);

        let (projected_at_deadline, required_monthly) = if months == 0 {
            (allocated, None)
        } else if r_monthly.abs() <= 1e-12 {
            let proj = allocated + planned_monthly * f64::from(months);
            let req = (infl_target - allocated).max(0.0) / f64::from(months);
            (round_currency(proj, &ccy), Some(round_currency(req, &ccy)))
        } else {
            let growth = (1.0 + r_monthly).powi(months as i32);
            let fv_alloc = allocated * growth;
            let annuity = (growth - 1.0) / r_monthly;
            let proj = fv_alloc + planned_monthly * annuity;
            let req = (infl_target - fv_alloc).max(0.0) / annuity;
            (round_currency(proj, &ccy), Some(round_currency(req, &ccy)))
        };

        let gap_deadline_native =
            round_currency((infl_target - projected_at_deadline).max(0.0), &ccy);
        let gap_deadline_rep = fx_to_rep.map(|r| round_currency(gap_deadline_native * r, &rep_ccy));

        // Native currency income / FX lock funding constraint check (Exact Scenario D!)
        let native_income = plan
            .and_then(|p| p.monthly_income_by_currency.get(&ccy).copied())
            .unwrap_or(0.0)
            + plan
                .and_then(|p| {
                    p.monthly_business_distribution_by_currency
                        .get(&ccy)
                        .copied()
                })
                .unwrap_or(0.0);

        if gap_today_native > 1e-6 && !g.contribution_rule.allow_fx_conversion {
            let src_ccy = g.contribution_rule.source_currency.to_ascii_uppercase();
            if src_ccy != ccy {
                fx_mismatch = true;
                fx_mismatch_detail = Some(format!(
                    "Goal is denominated in {ccy}, contribution source is {src_ccy}, and FX conversion is disallowed."
                ));
                funding_constraints.push(format!(
                    "FX conversion disallowed: cannot convert {src_ccy} contributions into {ccy}."
                ));
            }
            if native_income <= 1e-6 {
                let req_str = required_monthly
                    .map(|r| format!("{r:.2} {ccy}/month"))
                    .unwrap_or_else(|| format!("{gap_today_native:.2} {ccy}"));
                funding_constraints.push(format!(
                    "No recurring {ccy} income or allowed FX transfer to close the {req_str} gap."
                ));
            }
        }

        if let Some(ref hp) = g.home_purchase_plan {
            let remaining_installments: f64 = hp.installments.iter().map(|i| i.amount).sum();
            let cash_needed_before_mortgage =
                (hp.purchase_price - hp.mortgage_principal - hp.deposit_paid + hp.closing_costs)
                    .max(0.0);
            if remaining_installments > 0.0
                && (remaining_installments - cash_needed_before_mortgage).abs() > 1.0
            {
                warnings.push(format!(
                    "Home purchase goal '{}' installment schedule ({remaining_installments:.0} {ccy}) differs from price - deposit - mortgage + closing ({cash_needed_before_mortgage:.0} {ccy}).",
                    g.name
                ));
            }
        }

        let (home_pmt, home_reset_pmt) = g
            .home_purchase_plan
            .as_ref()
            .map(|hp| {
                let base = monthly_mortgage_payment(
                    hp.mortgage_principal,
                    hp.initial_apr,
                    hp.mortgage_term_months,
                );
                let reset = match (hp.rate_reset_month, hp.rate_reset_apr) {
                    (Some(rm), Some(rapr)) if rm < hp.mortgage_term_months => {
                        let rem_bal = remaining_mortgage_balance(
                            hp.mortgage_principal,
                            hp.initial_apr,
                            hp.mortgage_term_months,
                            rm,
                        );
                        Some(round_currency(
                            monthly_mortgage_payment(rem_bal, rapr, hp.mortgage_term_months - rm),
                            &ccy,
                        ))
                    }
                    _ => None,
                };
                (Some(round_currency(base, &ccy)), reset)
            })
            .unwrap_or((None, None));

        let status = if !balance_sheet.data_complete {
            "unverified_incomplete_data".to_string()
        } else if gap_today_native <= 1e-6 {
            "funded".to_string()
        } else if !funding_constraints.is_empty() {
            "constrained".to_string()
        } else if gap_deadline_native <= 1e-6 {
            "on_track".to_string()
        } else {
            "underfunded".to_string()
        };

        total_alloc_rep += alloc_rep;
        total_uncovered_rep += gap_today_rep.unwrap_or(0.0);

        assessments.push(GoalFundingAssessment {
            goal_id: g.goal_id.clone(),
            name: g.name.clone(),
            goal_kind: g.goal_kind,
            priority: prio,
            currency: ccy,
            deadline_date: g.deadline_date,
            months_to_deadline: months,
            target_amount_native: round_currency(g.target_amount, &g.currency),
            inflation_adjusted_target_native: infl_target,
            allocated_today_native: allocated,
            allocated_today_reporting: alloc_rep,
            native_coverage_pct: (native_cov_pct * 100.0).round() / 100.0,
            projected_at_deadline_native: projected_at_deadline,
            uncovered_gap_today_native: gap_today_native,
            uncovered_gap_today_reporting: gap_today_rep,
            uncovered_gap_at_deadline_native: gap_deadline_native,
            uncovered_gap_at_deadline_reporting: gap_deadline_rep,
            required_monthly_contribution_native: required_monthly,
            planned_monthly_contribution_native: round_currency(planned_monthly, &g.currency),
            fx_mismatch,
            fx_mismatch_detail,
            funding_constraints,
            status,
            home_mortgage_monthly_payment: home_pmt,
            home_mortgage_post_reset_payment: home_reset_pmt,
            definitive_claim_allowed: balance_sheet.data_complete,
        });
    }

    let mut remaining_unallocated = IndexMap::new();
    for (c, v) in liquid_pool_by_ccy {
        remaining_unallocated.insert(c.clone(), round_currency(v, &c));
    }

    GoalPortfolioSummary {
        manifest: balance_sheet.manifest.clone(),
        reporting_currency: rep_ccy.clone(),
        data_complete: balance_sheet.data_complete,
        assessments,
        total_allocated_reporting: round_currency(total_alloc_rep, &rep_ccy),
        total_uncovered_today_reporting: round_currency(total_uncovered_rep, &rep_ccy),
        remaining_unallocated_by_currency: remaining_unallocated,
        conflicts,
        warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

/// Non-destructively compare two named plans on matched balance sheet, goals, and FX.
#[allow(clippy::too_many_arguments)]
pub fn compare_plans(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    baseline: &WealthPlanRecord,
    comparison: &WealthPlanRecord,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    horizon_months: u32,
) -> PlanComparisonResult {
    let base_proj = run_deterministic_projection(
        balance_sheet,
        goals,
        baseline,
        fx_per_usd,
        as_of_date,
        horizon_months,
    );
    let comp_proj = run_deterministic_projection(
        balance_sheet,
        goals,
        comparison,
        fx_per_usd,
        as_of_date,
        horizon_months,
    );
    let comp_goal_map: HashMap<&str, &GoalFundingAssessment> = comp_proj
        .goal_outcomes
        .iter()
        .map(|g| (g.goal_id.as_str(), g))
        .collect();

    let mut goal_diffs = Vec::new();
    for bg in &base_proj.goal_outcomes {
        if let Some(cg) = comp_goal_map.get(bg.goal_id.as_str()) {
            goal_diffs.push(PlanGoalDiffRow {
                goal_id: bg.goal_id.clone(),
                name: bg.name.clone(),
                currency: bg.currency.clone(),
                baseline_gap_native: bg.uncovered_gap_at_deadline_native,
                comparison_gap_native: cg.uncovered_gap_at_deadline_native,
                delta_gap_native: round_currency(
                    cg.uncovered_gap_at_deadline_native - bg.uncovered_gap_at_deadline_native,
                    &bg.currency,
                ),
                baseline_status: bg.status.clone(),
                comparison_status: cg.status.clone(),
            });
        }
    }

    let mut assumption_diffs = Vec::new();
    if (baseline.assumptions.expected_equity_return - comparison.assumptions.expected_equity_return)
        .abs()
        > 1e-6
    {
        assumption_diffs.push(format!(
            "Expected equity return: {:.2}% -> {:.2}%",
            baseline.assumptions.expected_equity_return * 100.0,
            comparison.assumptions.expected_equity_return * 100.0
        ));
    }
    if (baseline.assumptions.annual_inflation_rate - comparison.assumptions.annual_inflation_rate)
        .abs()
        > 1e-6
    {
        assumption_diffs.push(format!(
            "Inflation rate: {:.2}% -> {:.2}%",
            baseline.assumptions.annual_inflation_rate * 100.0,
            comparison.assumptions.annual_inflation_rate * 100.0
        ));
    }
    if baseline.events.len() != comparison.events.len() {
        assumption_diffs.push(format!(
            "Timeline events: {} -> {}",
            baseline.events.len(),
            comparison.events.len()
        ));
    }

    let rep_ccy = balance_sheet.reporting_currency.clone();
    PlanComparisonResult {
        baseline_plan_id: baseline.plan_id.clone(),
        baseline_name: baseline.name.clone(),
        comparison_plan_id: comparison.plan_id.clone(),
        comparison_name: comparison.name.clone(),
        reporting_currency: rep_ccy.clone(),
        terminal_net_worth_baseline: base_proj.terminal_net_worth_nominal,
        terminal_net_worth_comparison: comp_proj.terminal_net_worth_nominal,
        terminal_net_worth_delta: round_currency(
            comp_proj.terminal_net_worth_nominal - base_proj.terminal_net_worth_nominal,
            &rep_ccy,
        ),
        first_deficit_baseline: base_proj.first_deficit_date,
        first_deficit_comparison: comp_proj.first_deficit_date,
        goal_diffs,
        assumption_diffs,
    }
}

// ============================================================================
// 5. Shared Monthly Trajectory Engine: Deterministic + Seeded Long-Horizon MC
// ============================================================================

#[derive(Debug, Clone)]
struct TrajectoryOutput {
    points: Vec<MonthlyProjectionPoint>,
    first_deficit_month: Option<u32>,
    first_deficit_date: Option<NaiveDate>,
    first_deficit_amount: Option<f64>,
    first_deficit_currency: Option<String>,
    goal_shortfalls: Vec<f64>,
    goal_funded_on_time: Vec<bool>,
}

/// Shared monthly simulation kernel executed by BOTH deterministic planning and every
/// Monte Carlo path. With `zero_vol == true`, shocks are identically zero so every MC path
/// reproduces the deterministic trajectory identically.
#[allow(clippy::too_many_arguments)]
fn run_trajectory_kernel(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    plan: &WealthPlanRecord,
    assumptions: &PlanningAssumptions,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    horizon_months: u32,
    monthly_shocks: Option<&[(f64, f64, f64)]>, // (z_eq, z_bond, z_fx) per month
    record_points: bool,
) -> TrajectoryOutput {
    let rep_ccy = balance_sheet.reporting_currency.as_str();
    let h = horizon_months.clamp(1, 600);

    // Opening state separated into liquid cash, marketable investable (equity/bond split 75/25 by default),
    // restricted assets (with unlock dates), illiquid assets, and liabilities.
    let mut liquid_cash = balance_sheet.cash_on_hand;
    let protected_reserve_floor = balance_sheet.protected_reserves;
    let mut foreign_cash_share = {
        let foreign_cash: f64 = balance_sheet
            .liquidity_by_currency
            .iter()
            .filter(|r| r.currency != rep_ccy)
            .filter_map(|r| {
                r.fx_to_reporting
                    .map(|fx| (r.immediate_cash_native + r.near_cash_native) * fx)
            })
            .sum();
        if liquid_cash > 1e-6 {
            (foreign_cash / liquid_cash).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let mut investable_eq = balance_sheet.marketable_proceeds_before_sale_costs * 0.8;
    let mut investable_bond = balance_sheet.marketable_proceeds_before_sale_costs * 0.2;
    let foreign_inv_share = {
        let total_mkt = balance_sheet.marketable_proceeds_before_sale_costs;
        let foreign_mkt: f64 = balance_sheet
            .liquidity_by_currency
            .iter()
            .filter(|r| r.currency != rep_ccy)
            .filter_map(|r| r.fx_to_reporting.map(|fx| r.marketable_native * fx))
            .sum();
        if total_mkt > 1e-6 {
            (foreign_mkt / total_mkt).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };

    // Track restricted items individually so each unlocks only on its `available_from_date`
    let mut restricted_buckets: Vec<(f64, Option<NaiveDate>)> = balance_sheet
        .inclusions
        .iter()
        .filter(|i| !i.is_liability && i.liquidity_tier == WealthLiquidityTier::Restricted)
        .filter_map(|i| i.reporting_value.map(|v| (v, i.available_from_date)))
        .collect();
    let illiquid_assets = balance_sheet.illiquid_assets;
    let mut liabilities = balance_sheet.liabilities;
    let mut monthly_debt_pmt = balance_sheet.monthly_debt_service;
    let mut debt_apr = 0.025_f64;

    // Base monthly cashflow streams converted to reporting currency
    let mut monthly_income: f64 = plan
        .monthly_income_by_currency
        .iter()
        .filter_map(|(c, a)| fx_rate_between(c, rep_ccy, fx_per_usd).map(|r| a * r))
        .sum();
    let mut monthly_biz_dist: f64 = plan
        .monthly_business_distribution_by_currency
        .iter()
        .filter_map(|(c, a)| fx_rate_between(c, rep_ccy, fx_per_usd).map(|r| a * r))
        .sum();
    let monthly_essential: f64 = plan
        .monthly_essential_expense_by_currency
        .iter()
        .filter_map(|(c, a)| fx_rate_between(c, rep_ccy, fx_per_usd).map(|r| a * r))
        .sum();
    let monthly_discretionary: f64 = plan
        .monthly_discretionary_expense_by_currency
        .iter()
        .filter_map(|(c, a)| fx_rate_between(c, rep_ccy, fx_per_usd).map(|r| a * r))
        .sum();

    // Pre-index active goals by deadline month offset
    let active_goals: Vec<&FinancialGoalRecord> = goals.iter().filter(|g| !g.archived).collect();
    let goal_deadlines: Vec<u32> = active_goals
        .iter()
        .map(|g| {
            g.deadline_date
                .map(|d| months_between(as_of_date, d))
                .unwrap_or(h)
        })
        .collect();
    let mut goal_shortfalls = vec![0.0_f64; active_goals.len()];
    let mut goal_funded_on_time = vec![true; active_goals.len()];

    // Pre-index timeline events by month index 1..=h
    let mut events_by_month: HashMap<u32, Vec<&TimelineEvent>> = HashMap::new();
    for ev in &plan.events {
        let m = months_between(as_of_date, ev.date).max(1);
        if m <= h {
            events_by_month.entry(m).or_default().push(ev);
        }
    }

    // Monthly deterministic growth & volatility rates
    let dt = 1.0 / 12.0;
    let net_drag = (assumptions.annual_fee_rate + assumptions.annual_tax_drag).clamp(0.0, 0.25);
    let r_eq_m = (1.0 + (assumptions.expected_equity_return - net_drag)).powf(dt) - 1.0;
    let r_bond_m = (1.0 + (assumptions.expected_bond_return - net_drag * 0.5)).powf(dt) - 1.0;
    let r_cash_m = (1.0 + assumptions.expected_cash_return).powf(dt) - 1.0;
    let infl_m = (1.0 + assumptions.annual_inflation_rate).powf(dt);
    let sig_eq_m = assumptions.expected_equity_vol.max(0.0) * dt.sqrt();
    let sig_bond_m = assumptions.expected_bond_vol.max(0.0) * dt.sqrt();
    let sig_fx_m = assumptions.annual_fx_vol.max(0.0) * dt.sqrt();

    let mut cum_inflation = 1.0_f64;
    let mut fx_multiplier = 1.0_f64;
    let mut first_deficit_month = None;
    let mut first_deficit_date = None;
    let mut first_deficit_amount = None;
    let mut first_deficit_currency = None;
    let mut points = if record_points {
        Vec::with_capacity(h as usize)
    } else {
        Vec::new()
    };

    for m in 1..=h {
        let step_date = add_months(as_of_date, m);
        cum_inflation *= infl_m;

        let (z_eq, z_bond, z_fx) = monthly_shocks
            .and_then(|s| s.get((m - 1) as usize).copied())
            .unwrap_or((0.0, 0.0, 0.0));

        // Update FX path (exact 1.0 when sig_fx_m == 0)
        let fx_step = if sig_fx_m > 0.0 {
            (-0.5 * sig_fx_m * sig_fx_m + sig_fx_m * z_fx).exp()
        } else {
            1.0
        };
        fx_multiplier *= fx_step;

        // Unlock restricted buckets whose available_from_date has arrived
        for (bal, unlock_opt) in &mut restricted_buckets {
            if let Some(ud) = *unlock_opt {
                if step_date >= ud && *bal > 0.0 {
                    investable_bond += *bal;
                    *bal = 0.0;
                }
            }
        }

        // Step 1: Dated timeline events affecting recurring streams or one-off flows
        let mut one_off_inflow = 0.0_f64;
        let mut one_off_outflow = 0.0_f64;
        if let Some(evs) = events_by_month.get(&m) {
            for ev in evs {
                let base_fx = fx_rate_between(&ev.currency, rep_ccy, fx_per_usd).unwrap_or(1.0);
                let eff_fx = if ev.currency.eq_ignore_ascii_case(rep_ccy) {
                    base_fx
                } else {
                    base_fx * fx_multiplier
                };
                let amt_rep = ev.amount * eff_fx;
                match ev.kind {
                    TimelineEventKind::SalaryChange => {
                        monthly_income = (monthly_income + amt_rep).max(0.0);
                    }
                    TimelineEventKind::HousingSupportLoss => {
                        monthly_income = (monthly_income - amt_rep.abs()).max(0.0);
                    }
                    TimelineEventKind::BusinessIncomeChange => {
                        monthly_biz_dist = (monthly_biz_dist + amt_rep).max(0.0);
                    }
                    TimelineEventKind::Bonus | TimelineEventKind::OneOffInflow => {
                        one_off_inflow += amt_rep.abs();
                    }
                    TimelineEventKind::OneOffExpense
                    | TimelineEventKind::TaxPayment
                    | TimelineEventKind::Relocation => {
                        one_off_outflow += amt_rep.abs();
                    }
                    TimelineEventKind::GoalInstallment => {
                        one_off_outflow += amt_rep.abs();
                    }
                    TimelineEventKind::MortgageDrawdown => {
                        liabilities += amt_rep.abs();
                        if let Some(apr) = ev.new_apr {
                            debt_apr = apr;
                        }
                        monthly_debt_pmt = monthly_mortgage_payment(liabilities, debt_apr, 300);
                    }
                    TimelineEventKind::RateReset => {
                        if let Some(new_apr) = ev.new_apr {
                            debt_apr = new_apr.max(0.0);
                            if liabilities > 0.0 {
                                monthly_debt_pmt = monthly_mortgage_payment(
                                    liabilities,
                                    debt_apr,
                                    (h.saturating_sub(m)).max(60),
                                );
                            }
                        }
                    }
                    TimelineEventKind::ContributionChange => {
                        // Tracked via surplus deployment automatically
                    }
                }
            }
        }

        // Step 2: Monthly inflows, inflation-adjusted expenses, and debt service (interest vs principal)
        let inflow_total = monthly_income + monthly_biz_dist + one_off_inflow;
        let expenses_total =
            (monthly_essential + monthly_discretionary) * cum_inflation + one_off_outflow;

        let mut actual_debt_service = 0.0_f64;
        if liabilities > 1e-6 {
            let interest = liabilities * (debt_apr / 12.0);
            let pmt = if monthly_debt_pmt > 0.0 {
                monthly_debt_pmt.min(liabilities + interest)
            } else {
                interest
            };
            let principal_paid = (pmt - interest).max(0.0).min(liabilities);
            liabilities = (liabilities - principal_paid).max(0.0);
            actual_debt_service = pmt;
        }

        // Step 3: Goal payments due in month m
        let mut goal_payments = 0.0_f64;
        for (idx, g) in active_goals.iter().enumerate() {
            if goal_deadlines[idx] == m {
                let base_fx = fx_rate_between(&g.currency, rep_ccy, fx_per_usd).unwrap_or(1.0);
                let eff_fx = if g.currency.eq_ignore_ascii_case(rep_ccy) {
                    base_fx
                } else {
                    base_fx * fx_multiplier
                };
                let target_native = if g.inflation_indexed {
                    let g_infl = g
                        .inflation_rate_override
                        .unwrap_or(assumptions.annual_inflation_rate);
                    g.target_amount * (1.0 + g_infl).powf(f64::from(m) / 12.0)
                } else {
                    g.target_amount
                };
                let needed_rep = target_native * eff_fx;
                let spendable_now = (liquid_cash - protected_reserve_floor).max(0.0)
                    + investable_eq
                    + investable_bond;
                if spendable_now + 1e-6 >= needed_rep {
                    goal_payments += needed_rep;
                    goal_funded_on_time[idx] = true;
                    goal_shortfalls[idx] = 0.0;
                } else {
                    goal_payments += spendable_now;
                    goal_funded_on_time[idx] = false;
                    goal_shortfalls[idx] = (needed_rep - spendable_now).max(0.0);
                }
            }
        }

        // Step 4: Apply net cash flow to liquid cash; liquidate investable assets if needed before deficit
        let net_cf = inflow_total - expenses_total - actual_debt_service - goal_payments;
        liquid_cash += net_cf;
        if liquid_cash < protected_reserve_floor {
            let need = protected_reserve_floor - liquid_cash;
            let from_bond = need.min(investable_bond);
            investable_bond -= from_bond;
            liquid_cash += from_bond;
            let rem = (protected_reserve_floor - liquid_cash).max(0.0);
            let from_eq = rem.min(investable_eq);
            investable_eq -= from_eq;
            liquid_cash += from_eq;
        }
        // Deploy excess cash above reserve buffer + 3 months expenses into investable portfolio
        let target_cash_buffer =
            protected_reserve_floor + (monthly_essential * cum_inflation * 3.0);
        if liquid_cash > target_cash_buffer + 1e-6 && monthly_income + monthly_biz_dist > 0.0 {
            let surplus = (liquid_cash - target_cash_buffer) * 0.5;
            liquid_cash -= surplus;
            investable_eq += surplus * 0.8;
            investable_bond += surplus * 0.2;
        }

        let shortfall_now = (protected_reserve_floor - liquid_cash).max(0.0);
        if shortfall_now > 1e-6 && first_deficit_month.is_none() {
            first_deficit_month = Some(m);
            first_deficit_date = Some(step_date);
            first_deficit_amount = Some(round_currency(shortfall_now, rep_ccy));
            first_deficit_currency = Some(rep_ccy.to_string());
        }

        // Step 5: Asset return compounding (net of fees/tax drag) + FX translation on foreign sleeves
        let eq_growth = if sig_eq_m > 0.0 {
            (1.0 + r_eq_m) * (-0.5 * sig_eq_m * sig_eq_m + sig_eq_m * z_eq).exp()
        } else {
            1.0 + r_eq_m
        };
        let bond_growth = if sig_bond_m > 0.0 {
            (1.0 + r_bond_m) * (-0.5 * sig_bond_m * sig_bond_m + sig_bond_m * z_bond).exp()
        } else {
            1.0 + r_bond_m
        };
        let inv_fx_factor = (1.0 - foreign_inv_share) + foreign_inv_share * fx_step;
        let cash_fx_factor = (1.0 - foreign_cash_share) + foreign_cash_share * fx_step;

        investable_eq = (investable_eq * eq_growth * inv_fx_factor).max(0.0);
        investable_bond = (investable_bond * bond_growth * inv_fx_factor).max(0.0);
        if liquid_cash > 0.0 {
            liquid_cash = liquid_cash * (1.0 + r_cash_m) * cash_fx_factor;
        } else {
            foreign_cash_share = 0.0;
        }
        for (bal, _) in &mut restricted_buckets {
            *bal = (*bal * bond_growth).max(0.0);
        }

        if record_points {
            let restricted_total: f64 = restricted_buckets.iter().map(|(b, _)| *b).sum();
            let investable_total = investable_eq + investable_bond;
            let nw_nom =
                liquid_cash + investable_total + restricted_total + illiquid_assets - liabilities;
            let nw_real = nw_nom / cum_inflation;
            let spendable_nom = (liquid_cash + investable_total - liabilities).max(0.0);
            let spendable_real = spendable_nom / cum_inflation;

            points.push(MonthlyProjectionPoint {
                month_index: m,
                date: step_date,
                income_reporting: round_currency(inflow_total, rep_ccy),
                expenses_and_taxes_reporting: round_currency(expenses_total, rep_ccy),
                debt_service_reporting: round_currency(actual_debt_service, rep_ccy),
                goal_payments_reporting: round_currency(goal_payments, rep_ccy),
                net_cashflow_reporting: round_currency(net_cf, rep_ccy),
                liquid_cash_nominal: round_currency(liquid_cash, rep_ccy),
                investable_assets_nominal: round_currency(investable_total, rep_ccy),
                restricted_assets_nominal: round_currency(restricted_total, rep_ccy),
                liabilities_nominal: round_currency(liabilities, rep_ccy),
                net_worth_nominal: round_currency(nw_nom, rep_ccy),
                net_worth_real: round_currency(nw_real, rep_ccy),
                spendable_resources_nominal: round_currency(spendable_nom, rep_ccy),
                spendable_resources_real: round_currency(spendable_real, rep_ccy),
                zero_return_net_worth_nominal: 0.0,
                shortfall_amount: round_currency(shortfall_now, rep_ccy),
            });
        }
    }

    TrajectoryOutput {
        points,
        first_deficit_month,
        first_deficit_date,
        first_deficit_amount,
        first_deficit_currency,
        goal_shortfalls,
        goal_funded_on_time,
    }
}

/// Deterministic monthly projection with nominal/real series, zero-return baseline,
/// explicit step ordering, and goal deadline assessment.
pub fn run_deterministic_projection(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    plan: &WealthPlanRecord,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    horizon_months: u32,
) -> DeterministicProjectionResult {
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let h = horizon_months.clamp(1, 600);
    let mut main = run_trajectory_kernel(
        balance_sheet,
        goals,
        plan,
        &plan.assumptions,
        fx_per_usd,
        as_of_date,
        h,
        None,
        true,
    );

    // Parallel zero-return baseline (keeps inflation, events, expenses, debt service identical)
    let mut zero_ret_assump = plan.assumptions.clone();
    zero_ret_assump.expected_equity_return = 0.0;
    zero_ret_assump.expected_bond_return = 0.0;
    zero_ret_assump.expected_cash_return = 0.0;
    zero_ret_assump.annual_fee_rate = 0.0;
    zero_ret_assump.annual_tax_drag = 0.0;
    let zero_base = run_trajectory_kernel(
        balance_sheet,
        goals,
        plan,
        &zero_ret_assump,
        fx_per_usd,
        as_of_date,
        h,
        None,
        true,
    );

    for (pt, zpt) in main.points.iter_mut().zip(zero_base.points.iter()) {
        pt.zero_return_net_worth_nominal = zpt.net_worth_nominal;
    }

    let term_nom = main
        .points
        .last()
        .map(|p| p.net_worth_nominal)
        .unwrap_or(balance_sheet.net_worth);
    let term_real = main
        .points
        .last()
        .map(|p| p.net_worth_real)
        .unwrap_or(balance_sheet.net_worth);
    let term_zero = zero_base
        .points
        .last()
        .map(|p| p.net_worth_nominal)
        .unwrap_or(balance_sheet.net_worth);

    let goal_summary = evaluate_goals(
        balance_sheet,
        goals,
        &plan.assumptions,
        Some(plan),
        fx_per_usd,
        as_of_date,
    );

    let mut manifest = balance_sheet.manifest.clone();
    manifest.plan_id = Some(plan.plan_id.clone());
    manifest.plan_version = Some(plan.version);
    manifest.assumptions_digest =
        short_digest(&serde_json::to_string(&plan.assumptions).unwrap_or_default());

    DeterministicProjectionResult {
        manifest,
        engine_version: DETERMINISTIC_PROJECTION_VERSION.to_string(),
        reporting_currency: rep_ccy,
        horizon_months: h,
        assumptions: plan.assumptions.clone(),
        step_ordering: vec![
            "1. Unlock restricted assets reaching available_from_date".into(),
            "2. Apply dated timeline events (salary, bonus, housing support loss, business changes, relocation, rate reset)".into(),
            "3. Record recurring income, inflation-adjusted expenses, taxes, and amortizing debt service".into(),
            "4. Fund scheduled goal deadlines from spendable resources".into(),
            "5. Reconcile liquid cash buffer (record first deficit if below protected reserve floor)".into(),
            "6. Compound equity, bond, cash, and restricted balances net of fee/tax drag & convert to real terms".into(),
        ],
        points: main.points,
        first_deficit_date: main.first_deficit_date,
        first_deficit_amount: main.first_deficit_amount,
        first_deficit_currency: main.first_deficit_currency,
        terminal_net_worth_nominal: term_nom,
        terminal_net_worth_real: term_real,
        terminal_zero_return_net_worth: term_zero,
        goal_outcomes: goal_summary.assessments,
        warnings: goal_summary.warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

/// Derive a deterministic 32-byte seed for path `path_index` so replays and matched
/// plan comparisons share identical random shock draws regardless of batch size.
fn derive_path_seed(base_seed: u64, path_index: usize) -> [u8; 32] {
    let mut hasher = Blake2s256::new();
    hasher.update(LONG_HORIZON_SAMPLER_VERSION.as_bytes());
    hasher.update(b"|");
    hasher.update(base_seed.to_le_bytes());
    hasher.update(b"|");
    hasher.update((path_index as u64).to_le_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    out
}

fn sample_standard_normal(rng: &mut StdRng) -> f64 {
    let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
    let u2: f64 = rng.gen::<f64>();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// Build lower-triangular Cholesky factor for `(equity, bond, fx)` correlations (PSD-clamped).
fn cholesky_3x3(eq_fx_corr: f64) -> Matrix3<f64> {
    let r_ef = eq_fx_corr.clamp(-0.85, 0.85);
    let r_eb = -0.15_f64;
    let r_bf = 0.05_f64;
    let corr = Matrix3::new(1.0, r_eb, r_ef, r_eb, 1.0, r_bf, r_ef, r_bf, 1.0);
    if let Some(chol) = corr.cholesky() {
        chol.l()
    } else {
        // Fallback: diagonally dominant shrunk correlation
        let shrunk = Matrix3::new(
            1.0,
            r_eb * 0.5,
            r_ef * 0.5,
            r_eb * 0.5,
            1.0,
            r_bf * 0.5,
            r_ef * 0.5,
            r_bf * 0.5,
            1.0,
        );
        shrunk
            .cholesky()
            .map(|c| c.l())
            .unwrap_or_else(Matrix3::identity)
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Seeded, bounded-batch, cancellable long-horizon Monte Carlo simulation.
/// Zero network calls and zero paid AI calls inside the simulation loop.
#[allow(clippy::too_many_arguments)]
pub fn run_long_horizon_monte_carlo(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    plan: &WealthPlanRecord,
    comparison_plan: Option<&WealthPlanRecord>,
    config: &MonteCarloConfig,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    cancel_flag: Option<&AtomicBool>,
) -> Result<MonteCarloSimulationResult> {
    let started = Instant::now();
    let h = config.horizon_months.clamp(1, 600);
    let num_paths = config.num_paths.clamp(1, 10_000);
    let batch_size = config.batch_size.clamp(100, 1_000);
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let assump = config
        .assumptions_override
        .as_ref()
        .unwrap_or(&plan.assumptions);

    let zero_vol = assump.expected_equity_vol <= 0.0
        && assump.expected_bond_vol <= 0.0
        && assump.annual_fx_vol <= 0.0;

    let det_ref = if zero_vol {
        Some(run_deterministic_projection(
            balance_sheet,
            goals,
            plan,
            fx_per_usd,
            as_of_date,
            h,
        ))
    } else {
        None
    };

    // Sample checkpoint months to bound memory comfortably inside Cloud Run 512 MiB
    let step_stride: u32 = if h <= 60 { 1 } else { 3 };
    let mut checkpoints: Vec<u32> = (step_stride..=h).step_by(step_stride as usize).collect();
    if checkpoints.last().copied() != Some(h) {
        checkpoints.push(h);
    }
    let num_cp = checkpoints.len();
    let cp_index_by_month: HashMap<u32, usize> = checkpoints
        .iter()
        .enumerate()
        .map(|(i, &m)| (m, i))
        .collect();

    let active_goals: Vec<&FinancialGoalRecord> = goals.iter().filter(|g| !g.archived).collect();
    let n_goals = active_goals.len();

    let mut nw_nom_matrix: Vec<Vec<f64>> = vec![Vec::with_capacity(num_paths); num_cp];
    let mut nw_real_matrix: Vec<Vec<f64>> = vec![Vec::with_capacity(num_paths); num_cp];
    let mut spendable_matrix: Vec<Vec<f64>> = vec![Vec::with_capacity(num_paths); num_cp];
    let mut goal_success_counts = vec![0_usize; n_goals];
    let mut goal_shortfalls_underfunded: Vec<Vec<f64>> = vec![Vec::new(); n_goals];
    let mut joint_success_count = 0_usize;
    let mut breach_months: Vec<u32> = Vec::new();
    let mut max_det_dev = 0.0_f64;

    // Optional matched-path comparison accumulators
    let mut comp_joint_success = 0_usize;
    let mut comp_terminal_nom: Vec<f64> = if comparison_plan.is_some() {
        Vec::with_capacity(num_paths)
    } else {
        Vec::new()
    };

    let chol = cholesky_3x3(assump.equity_fx_correlation);
    let mut shock_buf: Vec<(f64, f64, f64)> = Vec::with_capacity(h as usize);
    let mut peak_batch_bytes = 0_usize;

    let mut path_idx = 0_usize;
    while path_idx < num_paths {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Err(NamiError::Unavailable(
                "Monte Carlo simulation was cancelled by caller.".to_string(),
            ));
        }
        let batch_end = (path_idx + batch_size).min(num_paths);
        let batch_len = batch_end - path_idx;
        let est_batch_bytes = batch_len * std::mem::size_of::<f64>() * 3
            + (h as usize) * 24
            + num_cp * num_paths * 24;
        peak_batch_bytes = peak_batch_bytes.max(est_batch_bytes);

        for p in path_idx..batch_end {
            shock_buf.clear();
            if zero_vol {
                shock_buf.resize(h as usize, (0.0, 0.0, 0.0));
            } else {
                let mut rng = StdRng::from_seed(derive_path_seed(config.seed, p));
                for _ in 0..h {
                    let u0 = sample_standard_normal(&mut rng);
                    let u1 = sample_standard_normal(&mut rng);
                    let u2 = sample_standard_normal(&mut rng);
                    let z_eq = chol[(0, 0)] * u0;
                    let z_bond = chol[(1, 0)] * u0 + chol[(1, 1)] * u1;
                    let z_fx = chol[(2, 0)] * u0 + chol[(2, 1)] * u1 + chol[(2, 2)] * u2;
                    shock_buf.push((z_eq, z_bond, z_fx));
                }
            }

            let out = run_trajectory_kernel(
                balance_sheet,
                goals,
                plan,
                assump,
                fx_per_usd,
                as_of_date,
                h,
                Some(&shock_buf),
                true,
            );

            for pt in &out.points {
                if let Some(&ci) = cp_index_by_month.get(&pt.month_index) {
                    nw_nom_matrix[ci].push(pt.net_worth_nominal);
                    nw_real_matrix[ci].push(pt.net_worth_real);
                    spendable_matrix[ci].push(pt.spendable_resources_nominal);
                }
            }
            if let Some(ref dref) = det_ref {
                if let (Some(sim_last), Some(det_last)) = (out.points.last(), dref.points.last()) {
                    max_det_dev = max_det_dev
                        .max((sim_last.net_worth_nominal - det_last.net_worth_nominal).abs());
                }
            }

            let mut all_ok = true;
            for i in 0..n_goals {
                if out.goal_funded_on_time[i] {
                    goal_success_counts[i] += 1;
                } else {
                    all_ok = false;
                    goal_shortfalls_underfunded[i].push(out.goal_shortfalls[i]);
                }
            }
            if all_ok {
                joint_success_count += 1;
            }
            if let Some(bm) = out.first_deficit_month {
                breach_months.push(bm);
            }

            // Matched random paths for optional plan comparison!
            if let Some(cplan) = comparison_plan {
                let comp_out = run_trajectory_kernel(
                    balance_sheet,
                    goals,
                    cplan,
                    &cplan.assumptions,
                    fx_per_usd,
                    as_of_date,
                    h,
                    Some(&shock_buf),
                    true,
                );
                if comp_out.goal_funded_on_time.iter().all(|&ok| ok) {
                    comp_joint_success += 1;
                }
                if let Some(last) = comp_out.points.last() {
                    comp_terminal_nom.push(last.net_worth_nominal);
                }
            }
        }
        path_idx = batch_end;
    }

    let mut bands = Vec::with_capacity(num_cp);
    for (ci, &month_idx) in checkpoints.iter().enumerate() {
        nw_nom_matrix[ci].sort_by(|a, b| a.total_cmp(b));
        nw_real_matrix[ci].sort_by(|a, b| a.total_cmp(b));
        spendable_matrix[ci].sort_by(|a, b| a.total_cmp(b));
        bands.push(MonteCarloPercentileBand {
            month_index: month_idx,
            date: add_months(as_of_date, month_idx),
            net_worth_p10_nominal: round_currency(
                percentile_sorted(&nw_nom_matrix[ci], 0.10),
                &rep_ccy,
            ),
            net_worth_p50_nominal: round_currency(
                percentile_sorted(&nw_nom_matrix[ci], 0.50),
                &rep_ccy,
            ),
            net_worth_p90_nominal: round_currency(
                percentile_sorted(&nw_nom_matrix[ci], 0.90),
                &rep_ccy,
            ),
            net_worth_p10_real: round_currency(
                percentile_sorted(&nw_real_matrix[ci], 0.10),
                &rep_ccy,
            ),
            net_worth_p50_real: round_currency(
                percentile_sorted(&nw_real_matrix[ci], 0.50),
                &rep_ccy,
            ),
            net_worth_p90_real: round_currency(
                percentile_sorted(&nw_real_matrix[ci], 0.90),
                &rep_ccy,
            ),
            spendable_p10_nominal: round_currency(
                percentile_sorted(&spendable_matrix[ci], 0.10),
                &rep_ccy,
            ),
            spendable_p50_nominal: round_currency(
                percentile_sorted(&spendable_matrix[ci], 0.50),
                &rep_ccy,
            ),
            spendable_p90_nominal: round_currency(
                percentile_sorted(&spendable_matrix[ci], 0.90),
                &rep_ccy,
            ),
        });
    }

    let n_f = num_paths as f64;
    let mut goal_outcomes = Vec::with_capacity(n_goals);
    for (i, g) in active_goals.iter().enumerate() {
        let prob = goal_success_counts[i] as f64 / n_f;
        let se = (prob * (1.0 - prob) / n_f).sqrt();
        let sf = &mut goal_shortfalls_underfunded[i];
        sf.sort_by(|a, b| a.total_cmp(b));
        let mean_sf = if sf.is_empty() {
            0.0
        } else {
            sf.iter().sum::<f64>() / (sf.len() as f64)
        };
        let p90_sf = percentile_sorted(sf, 0.90);
        goal_outcomes.push(GoalMonteCarloOutcome {
            goal_id: g.goal_id.clone(),
            name: g.name.clone(),
            currency: g.currency.clone(),
            deadline_date: g.deadline_date,
            on_time_funding_probability: (prob * 10_000.0).round() / 10_000.0,
            probability_standard_error: (se * 10_000.0).round() / 10_000.0,
            mean_shortfall_when_underfunded: round_currency(mean_sf, &rep_ccy),
            p90_shortfall_when_underfunded: round_currency(p90_sf, &rep_ccy),
        });
    }

    let joint_prob = joint_success_count as f64 / n_f;
    let joint_se = (joint_prob * (1.0 - joint_prob) / n_f).sqrt();
    let breach_prob = breach_months.len() as f64 / n_f;
    breach_months.sort_unstable();
    let median_breach_month = if breach_months.is_empty() {
        None
    } else {
        Some(breach_months[breach_months.len() / 2])
    };
    let median_breach_date = median_breach_month.map(|m| add_months(as_of_date, m));

    let last_band = bands.last();
    let term_p10 = last_band.map(|b| b.net_worth_p10_nominal).unwrap_or(0.0);
    let term_p50 = last_band.map(|b| b.net_worth_p50_nominal).unwrap_or(0.0);
    let term_p90 = last_band.map(|b| b.net_worth_p90_nominal).unwrap_or(0.0);
    let term_p50_real = last_band.map(|b| b.net_worth_p50_real).unwrap_or(0.0);

    let (comp_delta_joint, comp_delta_p50) = if comparison_plan.is_some() {
        comp_terminal_nom.sort_by(|a, b| a.total_cmp(b));
        let cp50 = round_currency(percentile_sorted(&comp_terminal_nom, 0.50), &rep_ccy);
        let cjoint = comp_joint_success as f64 / n_f;
        (
            Some(((cjoint - joint_prob) * 10_000.0).round() / 10_000.0),
            Some(round_currency(cp50 - term_p50, &rep_ccy)),
        )
    } else {
        (None, None)
    };

    let mut missing_coverage_notes = Vec::new();
    if balance_sheet.unknown_value_count > 0 {
        missing_coverage_notes.push(format!(
            "{} balance-sheet item(s) lack valuation or FX and are excluded from simulated opening wealth.",
            balance_sheet.unknown_value_count
        ));
    }
    if balance_sheet.unmodeled_assets > 0.0 {
        missing_coverage_notes.push(format!(
            "Unmodeled/restricted assets ({:.0} {rep_ccy}) compound at bond/fixed-income assumptions rather than equity beta paths.",
            balance_sheet.unmodeled_assets
        ));
    }

    let mut manifest = balance_sheet.manifest.clone();
    manifest.plan_id = Some(plan.plan_id.clone());
    manifest.plan_version = Some(plan.version);
    manifest.assumptions_digest = short_digest(&serde_json::to_string(assump).unwrap_or_default());

    Ok(MonteCarloSimulationResult {
        manifest,
        sampler_version: LONG_HORIZON_SAMPLER_VERSION.to_string(),
        horizon_scope_notice: "Long-horizon planning Monte Carlo (monthly lognormal asset/FX assumptions). Strictly separate from Nami's 1-week FHS Predictive Stress VaR/ES engine — short-horizon tail losses are never extrapolated into lifetime returns, and AI narratives never assign probabilities.".to_string(),
        calibration_and_limitations: vec![
            format!(
                "Correlated monthly log-returns (equity vol {:.1}%, bond vol {:.1}%, FX vol {:.1}%, equity-FX corr {:.2}) with zero drift bias.",
                assump.expected_equity_vol * 100.0,
                assump.expected_bond_vol * 100.0,
                assump.annual_fx_vol * 100.0,
                assump.equity_fx_correlation
            ),
            "User-editable long-term return/volatility assumptions apply when empirical asset history is short or value-only.".into(),
            "Monte Carlo standard error decreases as 1/sqrt(num_paths); inspect probability_standard_error alongside point estimates.".into(),
        ],
        seed: config.seed,
        num_paths,
        batch_size,
        horizon_months: h,
        reporting_currency: rep_ccy,
        percentile_bands: bands,
        goal_outcomes,
        joint_goal_success_probability: (joint_prob * 10_000.0).round() / 10_000.0,
        joint_success_standard_error: (joint_se * 10_000.0).round() / 10_000.0,
        liquidity_breach_probability: (breach_prob * 10_000.0).round() / 10_000.0,
        median_first_breach_month: median_breach_month,
        median_first_breach_date: median_breach_date,
        terminal_net_worth_p10_nominal: term_p10,
        terminal_net_worth_p50_nominal: term_p50,
        terminal_net_worth_p90_nominal: term_p90,
        terminal_net_worth_p50_real: term_p50_real,
        max_deterministic_deviation: if zero_vol { Some(max_det_dev) } else { None },
        comparison_delta_joint_success: comp_delta_joint,
        comparison_delta_terminal_p50: comp_delta_p50,
        runtime_ms: started.elapsed().as_millis() as u64,
        peak_batch_memory_bytes: peak_batch_bytes,
        missing_coverage_notes,
        warnings: vec![],
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    })
}

// ============================================================================
// 6. Integrated Household Stress Engine (Scenario C + F)
// ============================================================================

/// Resolve currency shock vs `reporting_currency` from explicit currency shocks or pair shocks
/// (e.g. `USDJPY: -0.10` when reporting in `JPY` yields `-0.10` on `USD` assets).
fn resolve_fx_shock_vs_reporting(item_ccy: &str, rep_ccy: &str, spec: &HouseholdStressSpec) -> f64 {
    let ic = item_ccy.trim().to_ascii_uppercase();
    let rc = rep_ccy.trim().to_ascii_uppercase();
    if ic == rc {
        return 0.0;
    }
    if let Some(&s) = spec.fx_shocks_vs_reporting_pct.get(&ic) {
        return s;
    }
    let direct_pair = format!("{ic}{rc}");
    if let Some(&s) = spec.fx_pair_shocks_pct.get(&direct_pair) {
        return s;
    }
    let inverse_pair = format!("{rc}{ic}");
    if let Some(&s) = spec.fx_pair_shocks_pct.get(&inverse_pair) {
        if 1.0 + s > 1e-6 {
            return (1.0 / (1.0 + s)) - 1.0;
        }
    }
    0.0
}

/// Apply combined market, FX, property, rate, employment, housing support, business, and
/// accelerated-payment shocks on one consistent timeline, reconciling each component once.
pub fn run_household_stress(
    balance_sheet: &HouseholdBalanceSheet,
    goals: &[FinancialGoalRecord],
    plan: Option<&WealthPlanRecord>,
    spec: &HouseholdStressSpec,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
) -> HouseholdStressResult {
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let mut warnings = Vec::new();
    let mut position_impacts = Vec::with_capacity(balance_sheet.inclusions.len());

    let mut total_price_eff = 0.0_f64;
    let mut total_fx_eff = 0.0_f64;
    let mut total_compounded_eff = 0.0_f64;
    let mut total_property_eff = 0.0_f64;
    let mut unmodeled_exposure = 0.0_f64;
    let mut unmodeled_item_ids = Vec::new();

    // Clone stressed balance sheet copy for downstream goal & timeline evaluation
    let mut stressed_bs = balance_sheet.clone();
    let mut stressed_fx = fx_per_usd.clone();
    let usd_vs_rep = if rep_ccy == "USD" {
        0.0
    } else {
        resolve_fx_shock_vs_reporting("USD", &rep_ccy, spec)
    };
    let rep_scale = (1.0 + usd_vs_rep).max(1e-6);
    if rep_ccy != "USD" && usd_vs_rep.abs() > 1e-12 {
        if let Some(rep_per_usd) = stressed_fx.get_mut(&rep_ccy) {
            *rep_per_usd *= rep_scale;
        }
    }
    for (ccy, rate) in stressed_fx.iter_mut() {
        if ccy.eq_ignore_ascii_case("USD") || ccy.eq_ignore_ascii_case(&rep_ccy) {
            continue;
        }
        let s = resolve_fx_shock_vs_reporting(ccy, &rep_ccy, spec);
        *rate = (*rate * rep_scale) / (1.0 + s).max(1e-6);
    }

    let mut cash_fx_delta = 0.0_f64;
    let mut mkt_delta = 0.0_f64;

    for (idx, inc) in balance_sheet.inclusions.iter().enumerate() {
        let base_rep = inc.reporting_value.unwrap_or(0.0);
        let fx_shock = resolve_fx_shock_vs_reporting(&inc.currency, &rep_ccy, spec);

        let is_equity_covered = inc.risk_modeled
            && !inc.is_liability
            && matches!(
                inc.account_kind,
                WealthAccountKind::Equity
                    | WealthAccountKind::BrokerageInvestment
                    | WealthAccountKind::MutualFundPer10k
                    | WealthAccountKind::DigitalAsset
            );
        let is_property = !inc.is_liability && inc.account_kind == WealthAccountKind::Property;

        let price_shock = if is_equity_covered {
            spec.ticker_shocks_pct
                .get(&inc.item_id)
                .or_else(|| spec.ticker_shocks_pct.get(&inc.name))
                .copied()
                .unwrap_or(spec.equity_price_shock_pct)
        } else if is_property {
            spec.property_shock_pct
        } else {
            0.0
        };

        let sign = if inc.is_liability { -1.0 } else { 1.0 };
        let pure_price = base_rep * price_shock;
        let pure_fx = base_rep * fx_shock;
        let compounded = base_rep * price_shock * fx_shock;
        let stressed_rep =
            round_currency(base_rep * (1.0 + price_shock) * (1.0 + fx_shock), &rep_ccy);
        let total_change = round_currency(sign * (stressed_rep - base_rep), &rep_ccy);

        if let Some(st_inc) = stressed_bs.inclusions.get_mut(idx) {
            st_inc.reporting_value = Some(stressed_rep);
            if let Some(nv) = st_inc.native_value {
                st_inc.native_value = Some(round_currency(nv * (1.0 + price_shock), &inc.currency));
            }
        }

        if is_property {
            total_property_eff += pure_price;
        } else if is_equity_covered {
            total_price_eff += pure_price;
            total_compounded_eff += compounded;
        }
        total_fx_eff += sign * pure_fx;

        if !inc.is_liability {
            if matches!(
                inc.liquidity_tier,
                WealthLiquidityTier::ImmediateCash | WealthLiquidityTier::NearCash
            ) {
                cash_fx_delta += stressed_rep - base_rep;
            } else if inc.liquidity_tier == WealthLiquidityTier::Marketable {
                mkt_delta += stressed_rep - base_rep;
            }
        }

        let risk_covered = is_equity_covered || is_property;
        let note = if !risk_covered && !inc.is_liability {
            if !matches!(
                inc.liquidity_tier,
                WealthLiquidityTier::ImmediateCash | WealthLiquidityTier::NearCash
            ) {
                unmodeled_exposure += base_rep;
                unmodeled_item_ids.push(inc.item_id.clone());
                "Stays on balance sheet outside direct equity risk coverage.".to_string()
            } else if fx_shock.abs() > 1e-12 {
                format!("Cash translated at {:+.1}% FX shock.", fx_shock * 100.0)
            } else {
                "Cash sleeve unchanged.".to_string()
            }
        } else if compounded.abs() > 1e-6 {
            format!(
                "Compounded move: price {:+.1}% + FX {:+.1}% + cross term {:+.0} {rep_ccy}.",
                price_shock * 100.0,
                fx_shock * 100.0,
                compounded
            )
        } else {
            "Shock applied once to covered exposure.".to_string()
        };

        position_impacts.push(StressPositionImpact {
            item_id: inc.item_id.clone(),
            name: inc.name.clone(),
            account_kind: inc.account_kind,
            currency: inc.currency.clone(),
            baseline_reporting: base_rep,
            stressed_reporting: stressed_rep,
            price_effect_reporting: round_currency(sign * pure_price, &rep_ccy),
            fx_effect_reporting: round_currency(sign * pure_fx, &rep_ccy),
            compounded_interaction_reporting: round_currency(sign * compounded, &rep_ccy),
            total_change_reporting: total_change,
            risk_covered,
            note,
        });
    }

    let nw_immediate_change = round_currency(
        position_impacts
            .iter()
            .map(|p| p.total_change_reporting)
            .sum(),
        &rep_ccy,
    );
    let stressed_nw = round_currency(balance_sheet.net_worth + nw_immediate_change, &rep_ccy);
    let stressed_avail_cash = round_currency(
        balance_sheet.available_cash_after_commitments_all_ccy_spot + cash_fx_delta,
        &rep_ccy,
    );

    stressed_bs.net_worth = stressed_nw;
    stressed_bs.gross_assets =
        round_currency(balance_sheet.gross_assets + nw_immediate_change, &rep_ccy);
    stressed_bs.cash_on_hand = round_currency(balance_sheet.cash_on_hand + cash_fx_delta, &rep_ccy);
    stressed_bs.marketable_proceeds_before_sale_costs = round_currency(
        balance_sheet.marketable_proceeds_before_sale_costs + mkt_delta,
        &rep_ccy,
    );
    stressed_bs.available_cash_after_commitments_all_ccy_spot = stressed_avail_cash;

    // Forward cashflow / liquidity / goal stress over spec.horizon_months
    let has_timeline_shock = spec.employment_income_shock_pct.abs() > 1e-9
        || spec.housing_support_loss_monthly.abs() > 1e-9
        || spec.business_distribution_shock_pct.abs() > 1e-9
        || spec.mortgage_rate_shock_apr.abs() > 1e-9
        || spec.accelerated_payment.is_some();

    let mut liability_rate_effect = 0.0_f64;
    let mut cumulative_income_payment_effect = 0.0_f64;
    let mut first_breach_date = None;
    let mut first_breach_amt = None;
    let mut first_breach_ccy = None;

    let mut stressed_plan = plan.cloned().unwrap_or_else(|| WealthPlanRecord {
        plan_id: "stress_ephemeral".into(),
        owner_id: String::new(),
        household_id: balance_sheet.manifest.household_id.clone(),
        name: "Stress Baseline".into(),
        version: 1,
        is_active: false,
        reporting_currency: rep_ccy.clone(),
        assumptions: PlanningAssumptions {
            expected_equity_return: 0.0,
            expected_bond_return: 0.0,
            expected_cash_return: 0.0,
            annual_inflation_rate: 0.0,
            annual_fee_rate: 0.0,
            annual_tax_drag: 0.0,
            ..Default::default()
        },
        events: vec![],
        goal_priority_overrides: IndexMap::new(),
        goal_contribution_overrides: IndexMap::new(),
        monthly_income_by_currency: IndexMap::new(),
        monthly_essential_expense_by_currency: IndexMap::new(),
        monthly_discretionary_expense_by_currency: IndexMap::new(),
        monthly_business_distribution_by_currency: IndexMap::new(),
        notes: None,
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    });

    if has_timeline_shock {
        let horizon = spec.horizon_months.clamp(1, 120);
        // Income & housing support shocks
        let mut monthly_income_loss = 0.0_f64;
        for (c, amt) in stressed_plan.monthly_income_by_currency.iter_mut() {
            let delta = *amt * spec.employment_income_shock_pct;
            *amt = (*amt + delta).max(0.0);
            if let Some(r) = fx_rate_between(c, &rep_ccy, &stressed_fx) {
                monthly_income_loss += delta * r;
            }
        }
        if spec.housing_support_loss_monthly > 0.0 {
            let hccy = spec
                .housing_support_loss_currency
                .as_deref()
                .unwrap_or(&rep_ccy)
                .to_ascii_uppercase();
            if let Some(r) = fx_rate_between(&hccy, &rep_ccy, &stressed_fx) {
                monthly_income_loss -= spec.housing_support_loss_monthly * r;
            }
            stressed_plan.events.push(TimelineEvent {
                event_id: "stress_housing_support".into(),
                date: add_months(as_of_date, 1),
                kind: TimelineEventKind::HousingSupportLoss,
                label: "Loss of employer housing support".into(),
                amount: spec.housing_support_loss_monthly,
                currency: hccy,
                entity_scope: EntityScope::Household,
                target_account_id: None,
                target_goal_id: None,
                new_apr: None,
            });
        }
        for (c, amt) in stressed_plan
            .monthly_business_distribution_by_currency
            .iter_mut()
        {
            let delta = *amt * spec.business_distribution_shock_pct;
            *amt = (*amt + delta).max(0.0);
            if let Some(r) = fx_rate_between(c, &rep_ccy, &stressed_fx) {
                monthly_income_loss += delta * r;
            }
        }
        cumulative_income_payment_effect += monthly_income_loss * f64::from(horizon);

        if spec.mortgage_rate_shock_apr.abs() > 1e-9 && balance_sheet.liabilities > 0.0 {
            let extra_monthly = balance_sheet.liabilities * (spec.mortgage_rate_shock_apr / 12.0);
            liability_rate_effect = -round_currency(extra_monthly * f64::from(horizon), &rep_ccy);
            stressed_plan.events.push(TimelineEvent {
                event_id: "stress_rate_reset".into(),
                date: add_months(as_of_date, 1),
                kind: TimelineEventKind::RateReset,
                label: "Mortgage rate reset shock".into(),
                amount: 0.0,
                currency: rep_ccy.clone(),
                entity_scope: EntityScope::Household,
                target_account_id: None,
                target_goal_id: None,
                new_apr: Some((0.025 + spec.mortgage_rate_shock_apr).max(0.0)),
            });
        }

        if let Some(ref accel) = spec.accelerated_payment {
            let pccy = accel.currency.to_ascii_uppercase();
            if let Some(r) = fx_rate_between(&pccy, &rep_ccy, &stressed_fx) {
                cumulative_income_payment_effect -= accel.amount.abs() * r;
            }
            stressed_plan.events.push(TimelineEvent {
                event_id: "stress_accel_payment".into(),
                date: add_months(as_of_date, accel.month_offset.max(1)),
                kind: TimelineEventKind::OneOffExpense,
                label: accel.label.clone(),
                amount: accel.amount.abs(),
                currency: pccy,
                entity_scope: EntityScope::Household,
                target_account_id: None,
                target_goal_id: accel.target_goal_id.clone(),
                new_apr: None,
            });
        }

        let traj = run_trajectory_kernel(
            &stressed_bs,
            goals,
            &stressed_plan,
            &stressed_plan.assumptions,
            &stressed_fx,
            as_of_date,
            horizon,
            None,
            true,
        );
        first_breach_date = traj.first_deficit_date;
        first_breach_amt = traj.first_deficit_amount;
        first_breach_ccy = traj.first_deficit_currency;
    }

    let stressed_goals = evaluate_goals(
        &stressed_bs,
        goals,
        &stressed_plan.assumptions,
        Some(&stressed_plan),
        &stressed_fx,
        as_of_date,
    );

    let first_underfunded_goal = stressed_goals.assessments.iter().find(|g| {
        g.uncovered_gap_at_deadline_native > 1e-6
            || g.status == "underfunded"
            || g.status == "constrained"
    });

    let what_breaks_first = match (first_breach_date, first_underfunded_goal) {
        (Some(bd), Some(g)) => format!(
            "Liquidity buffer breaches first on {bd} ({:.0} {}), and goal '{}' becomes underfunded by {:.2} {}.",
            first_breach_amt.unwrap_or(0.0),
            first_breach_ccy.as_deref().unwrap_or(&rep_ccy),
            g.name,
            g.uncovered_gap_at_deadline_native.max(g.uncovered_gap_today_native),
            g.currency
        ),
        (Some(bd), None) => format!(
            "Liquidity buffer breaches first on {bd} ({:.0} {}).",
            first_breach_amt.unwrap_or(0.0),
            first_breach_ccy.as_deref().unwrap_or(&rep_ccy)
        ),
        (None, Some(g)) => format!(
            "Goal '{}' is underfunded/constrained by {:.2} {} (no immediate cash buffer breach within horizon).",
            g.name,
            g.uncovered_gap_at_deadline_native.max(g.uncovered_gap_today_native),
            g.currency
        ),
        (None, None) => format!(
            "No liquidity breach or goal failure detected; net worth changes by {:+.0} {rep_ccy}.",
            nw_immediate_change
        ),
    };

    if unmodeled_exposure > 0.0 {
        warnings.push(format!(
            "{:.0} {rep_ccy} of balance-sheet assets ({} item(s)) sit outside direct equity risk coverage and are held constant.",
            unmodeled_exposure,
            unmodeled_item_ids.len()
        ));
    }

    HouseholdStressResult {
        manifest: balance_sheet.manifest.clone(),
        scenario_name: spec
            .name
            .clone()
            .unwrap_or_else(|| "Combined Household Stress".to_string()),
        reporting_currency: rep_ccy.clone(),
        baseline_net_worth: balance_sheet.net_worth,
        stressed_net_worth: stressed_nw,
        net_worth_change: nw_immediate_change,
        baseline_available_cash: balance_sheet.available_cash_after_commitments_all_ccy_spot,
        stressed_available_cash: stressed_avail_cash,
        reconciliation: StressComponentReconciliation {
            position_price_effect: round_currency(total_price_eff, &rep_ccy),
            fx_effect: round_currency(total_fx_eff, &rep_ccy),
            compounded_interaction_effect: round_currency(total_compounded_eff, &rep_ccy),
            property_effect: round_currency(total_property_eff, &rep_ccy),
            liability_and_rate_effect: liability_rate_effect,
            cumulative_income_and_payment_effect: round_currency(
                cumulative_income_payment_effect,
                &rep_ccy,
            ),
            total_net_worth_impact: nw_immediate_change,
            unmodeled_exposure_reporting: round_currency(unmodeled_exposure, &rep_ccy),
            unmodeled_item_ids,
        },
        position_impacts,
        first_liquidity_breach_date: first_breach_date,
        first_liquidity_breach_amount: first_breach_amt,
        first_liquidity_breach_currency: first_breach_ccy,
        affected_goals: stressed_goals.assessments,
        what_breaks_first,
        warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

// ============================================================================
// 7. Deterministic Explainable Insights ($0 AI)
// ============================================================================

/// Generate deterministic, prioritized household insights with exact numerical reasons
/// and drill-down links to the underlying views/rows. Zero paid AI calls.
pub fn compute_wealth_insights(
    balance_sheet: &HouseholdBalanceSheet,
    cashflow: &CashflowAnalysisResult,
    runway: &LiquidityRunwayResult,
    goals: &GoalPortfolioSummary,
) -> WealthInsightsResponse {
    let rep_ccy = balance_sheet.reporting_currency.clone();
    let mut insights: Vec<WealthInsight> = Vec::new();

    // 1. Immediate or projected liquidity deficit
    if let (Some(d), Some(amt), Some(ccy)) = (
        runway.projected_path_first_deficit_date,
        runway.projected_path_first_deficit_amount,
        runway.projected_path_first_deficit_currency.as_deref(),
    ) {
        insights.push(WealthInsight {
            insight_id: "ins_liquidity_deficit".into(),
            severity: WealthInsightSeverity::ActionRequired,
            category: "liquidity".into(),
            title: format!("Projected cash shortfall on {d}"),
            numerical_reason: format!(
                "Cash buffer drops below commitments by {amt:.0} {ccy} on {d} under the active cashflow path."
            ),
            impact_amount: Some(amt),
            currency: ccy.to_string(),
            drilldown_view: "cashflow".into(),
            target_ids: vec![],
        });
    }

    // 2. Underfunded or FX-constrained goals
    for g in &goals.assessments {
        if g.uncovered_gap_at_deadline_native > 1e-6 || !g.funding_constraints.is_empty() {
            let sev = if !g.funding_constraints.is_empty() || g.months_to_deadline <= 12 {
                WealthInsightSeverity::ActionRequired
            } else {
                WealthInsightSeverity::Warning
            };
            let reason = if let Some(first_c) = g.funding_constraints.first() {
                format!(
                    "Coverage {:.1}% ({:.2} / {:.2} {}); gap {:.2} {}. {first_c}",
                    g.native_coverage_pct,
                    g.allocated_today_native,
                    g.inflation_adjusted_target_native,
                    g.currency,
                    g.uncovered_gap_today_native,
                    g.currency
                )
            } else {
                format!(
                    "Projected gap at deadline is {:.2} {} (required {:.2} {}/mo vs planned {:.2} {}/mo).",
                    g.uncovered_gap_at_deadline_native,
                    g.currency,
                    g.required_monthly_contribution_native.unwrap_or(0.0),
                    g.currency,
                    g.planned_monthly_contribution_native,
                    g.currency
                )
            };
            insights.push(WealthInsight {
                insight_id: format!("ins_goal_{}", g.goal_id),
                severity: sev,
                category: "goals".into(),
                title: format!("Goal '{}' needs funding attention", g.name),
                numerical_reason: reason,
                impact_amount: g
                    .uncovered_gap_today_reporting
                    .or(Some(g.uncovered_gap_today_native)),
                currency: if g.uncovered_gap_today_reporting.is_some() {
                    rep_ccy.clone()
                } else {
                    g.currency.clone()
                },
                drilldown_view: "goals".into(),
                target_ids: vec![g.goal_id.clone()],
            });
        }
    }

    // 3. Unknown / missing valuation items
    if balance_sheet.unknown_value_count > 0 {
        let missing_ids: Vec<String> = balance_sheet
            .inclusions
            .iter()
            .filter(|i| i.reporting_value.is_none())
            .map(|i| i.item_id.clone())
            .collect();
        insights.push(WealthInsight {
            insight_id: "ins_unknown_valuations".into(),
            severity: WealthInsightSeverity::ActionRequired,
            category: "data_quality".into(),
            title: format!("{} item(s) missing price or valuation", balance_sheet.unknown_value_count),
            numerical_reason: format!(
                "{} balance-sheet item(s) lack both price and reported value (or FX rate); totals are labeled as known subtotals.",
                balance_sheet.unknown_value_count
            ),
            impact_amount: None,
            currency: rep_ccy.clone(),
            drilldown_view: "balance_sheet".into(),
            target_ids: missing_ids,
        });
    }

    // 4. Stale valuations
    if balance_sheet.stale_item_count > 0 {
        let stale_ids: Vec<String> = balance_sheet
            .inclusions
            .iter()
            .filter(|i| i.is_stale)
            .map(|i| i.item_id.clone())
            .collect();
        insights.push(WealthInsight {
            insight_id: "ins_stale_assets".into(),
            severity: WealthInsightSeverity::Warning,
            category: "staleness".into(),
            title: format!(
                "{} stale asset valuation(s)",
                balance_sheet.stale_item_count
            ),
            numerical_reason: format!(
                "{} account/position valuations are older than the freshness threshold.",
                balance_sheet.stale_item_count
            ),
            impact_amount: None,
            currency: rep_ccy.clone(),
            drilldown_view: "balance_sheet".into(),
            target_ids: stale_ids,
        });
    }

    // 5. Unusual spending spike (latest month > 125% of normalized average)
    if let Some(latest_m) = cashflow.months.last() {
        if cashflow.average_normalized_spending > 1e-6
            && latest_m.actual_spending > cashflow.average_normalized_spending * 1.25
        {
            let excess = latest_m.actual_spending - cashflow.average_normalized_spending;
            insights.push(WealthInsight {
                insight_id: format!("ins_spend_{}", latest_m.month),
                severity: WealthInsightSeverity::Warning,
                category: "spending".into(),
                title: format!("Spending spike in {}", latest_m.month),
                numerical_reason: format!(
                    "Actual spending ({:.0} {rep_ccy}) exceeded normalized average ({:.0} {rep_ccy}) by {:.0} {rep_ccy} (+{:.0}%).",
                    latest_m.actual_spending,
                    cashflow.average_normalized_spending,
                    excess,
                    (excess / cashflow.average_normalized_spending) * 100.0
                ),
                impact_amount: Some(round_currency(excess, &rep_ccy)),
                currency: rep_ccy.clone(),
                drilldown_view: "cashflow".into(),
                target_ids: vec![latest_m.month.clone()],
            });
        }
    }

    // 6. Single-position or single-currency concentration (> 50% of gross assets)
    if balance_sheet.gross_assets > 1e-6 {
        for inc in &balance_sheet.inclusions {
            if !inc.is_liability {
                if let Some(rv) = inc.reporting_value {
                    let share = rv / balance_sheet.gross_assets;
                    if share > 0.50 {
                        insights.push(WealthInsight {
                            insight_id: format!("ins_conc_{}", inc.item_id),
                            severity: WealthInsightSeverity::Info,
                            category: "concentration".into(),
                            title: format!("Concentrated holding: {}", inc.name),
                            numerical_reason: format!(
                                "'{}' represents {:.1}% ({:.0} {rep_ccy}) of gross household assets.",
                                inc.name,
                                share * 100.0,
                                rv
                            ),
                            impact_amount: Some(rv),
                            currency: rep_ccy.clone(),
                            drilldown_view: "balance_sheet".into(),
                            target_ids: vec![inc.item_id.clone()],
                        });
                    }
                }
            }
        }
    }

    // 7. Review queue pending items
    if cashflow.review_queue_count > 0 {
        insights.push(WealthInsight {
            insight_id: "ins_review_queue".into(),
            severity: WealthInsightSeverity::Info,
            category: "cashflow_review".into(),
            title: format!(
                "{} cashflow item(s) awaiting classification review",
                cashflow.review_queue_count
            ),
            numerical_reason: format!(
                "{} mixed or uncertain cashflow entries are flagged NeedsReview.",
                cashflow.review_queue_count
            ),
            impact_amount: None,
            currency: rep_ccy.clone(),
            drilldown_view: "cashflow".into(),
            target_ids: cashflow.review_queue_entry_ids.clone(),
        });
    }

    // Sort: ActionRequired -> Warning -> Info, then largest impact magnitude first
    insights.sort_by(|a, b| {
        let rank = |s: WealthInsightSeverity| match s {
            WealthInsightSeverity::ActionRequired => 0_u8,
            WealthInsightSeverity::Warning => 1_u8,
            WealthInsightSeverity::Info => 2_u8,
        };
        rank(a.severity).cmp(&rank(b.severity)).then_with(|| {
            b.impact_amount
                .unwrap_or(0.0)
                .total_cmp(&a.impact_amount.unwrap_or(0.0))
        })
    });

    let headline_issue = insights.first().cloned();
    WealthInsightsResponse {
        manifest: balance_sheet.manifest.clone(),
        headline_issue,
        insights,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nami_core::personal_wealth::{
        GoalContributionRule, GoalKind, ImportDataShape, ImportSourceKind, SnapshotItem,
        SourceLineage,
    };

    fn fixture_fx_a() -> IndexMap<String, f64> {
        // 150 JPY per USD, 110 JPY per SGD => SGD per USD = 150 / 110
        let mut fx = IndexMap::new();
        fx.insert("USD".into(), 1.0);
        fx.insert("JPY".into(), 150.0);
        fx.insert("SGD".into(), 150.0 / 110.0);
        fx.insert("HKD".into(), 7.8);
        fx
    }

    fn fixture_household() -> HouseholdConfigRecord {
        let now = Utc::now();
        HouseholdConfigRecord {
            household_id: "hh_synth".into(),
            owner_id: "admin".into(),
            name: "Synthetic Household".into(),
            base_reporting_currency: "JPY".into(),
            members: vec![],
            linked_portfolio_ids: vec![],
            linked_group_ids: vec![],
            linked_tag_filters: vec![],
            manual_fx_per_usd: fixture_fx_a(),
            fx_as_of_date: Some(NaiveDate::from_ymd_opt(2026, 12, 11).unwrap()),
            default_assumptions: PlanningAssumptions::default(),
            schema_version: 1,
            revision: 1,
            archived: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mk_acct(
        id: &str,
        name: &str,
        kind: WealthAccountKind,
        ccy: &str,
        units: Option<f64>,
        basis: QuoteBasis,
        price: Option<f64>,
        reported: Option<f64>,
        tier: WealthLiquidityTier,
        risk_modeled: bool,
    ) -> WealthAccountRecord {
        let now = Utc::now();
        WealthAccountRecord {
            account_id: id.into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            name: name.into(),
            institution_label: None,
            account_kind: kind,
            entity_scope: EntityScope::Household,
            member_label: Some("self".into()),
            currency: ccy.into(),
            is_liability: kind.is_default_liability(),
            is_future_commitment: kind.is_future_commitment(),
            units,
            quote_basis: basis,
            unit_price: price,
            reported_value: reported,
            ticker: if risk_modeled {
                Some("ACME".into())
            } else {
                None
            },
            valuation_source: "fixture".into(),
            valuation_as_of: Some(NaiveDate::from_ymd_opt(2026, 12, 11).unwrap()),
            liquidity_tier: tier,
            available_from_date: None,
            maturity_date: None,
            restrictions: vec![],
            tax_wrapper: None,
            locked: false,
            risk_modeled,
            mortgage_terms: None,
            source_lineage: SourceLineage {
                source_system: "manual".into(),
                external_account_key: Some(id.into()),
                ..Default::default()
            },
            tags: vec![],
            notes: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        }
    }

    fn fixture_accounts_a() -> (Vec<WealthAccountRecord>, Vec<ReservePolicyRecord>) {
        let now = Utc::now();
        let accts = vec![
            mk_acct(
                "acct_jpy_cash",
                "JPY Bank Cash",
                WealthAccountKind::BankCash,
                "JPY",
                None,
                QuoteBasis::FaceValue,
                None,
                Some(1_200_000.0),
                WealthLiquidityTier::ImmediateCash,
                false,
            ),
            mk_acct(
                "acct_sgd_cash",
                "SGD Bank Cash",
                WealthAccountKind::BankCash,
                "SGD",
                None,
                QuoteBasis::FaceValue,
                None,
                Some(2_000.0),
                WealthLiquidityTier::ImmediateCash,
                false,
            ),
            mk_acct(
                "acct_usd_eq",
                "Global Equity Lot 1",
                WealthAccountKind::Equity,
                "USD",
                Some(100.0),
                QuoteBasis::PerUnit,
                Some(50.0),
                None,
                WealthLiquidityTier::Marketable,
                true,
            ),
            mk_acct(
                "acct_pension",
                "Restricted Pension",
                WealthAccountKind::Pension,
                "JPY",
                None,
                QuoteBasis::ValueOnly,
                None,
                Some(300_000.0),
                WealthLiquidityTier::Restricted,
                false,
            ),
            mk_acct(
                "acct_card",
                "Primary Credit Card",
                WealthAccountKind::CreditCard,
                "JPY",
                None,
                QuoteBasis::FaceValue,
                None,
                Some(-120_000.0), // supplied negative; must canonicalize to +120,000 owed
                WealthLiquidityTier::Illiquid,
                false,
            ),
        ];
        let reserves = vec![ReservePolicyRecord {
            reserve_id: "res_jpy".into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            name: "Separate JPY Reserve".into(),
            currency: "JPY".into(),
            target_amount: 200_000.0,
            target_months_essential: None,
            account_ids: vec!["acct_jpy_cash".into()],
            protected_from_spending: true,
            protected_from_investing: true,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        }];
        (accts, reserves)
    }

    #[test]
    fn scenario_a_reconciliation_and_liquidity_exact() {
        let hh = fixture_household();
        let fx = fixture_fx_a();
        let (accts, reserves) = fixture_accounts_a();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

        let bs = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });

        assert!(bs.data_complete);
        assert_eq!(bs.gross_assets, 2_470_000.0);
        assert_eq!(bs.liabilities, 120_000.0);
        assert_eq!(bs.net_worth, 2_350_000.0);
        assert_eq!(bs.available_cash_after_commitments_base_ccy_only, 880_000.0);
        assert_eq!(
            bs.available_cash_after_commitments_all_ccy_spot,
            1_100_000.0
        );
    }

    #[test]
    fn scenario_b_overlap_distinct_lot_and_unknown_position() {
        let hh = fixture_household();
        let fx = fixture_fx_a();
        let (mut accts, reserves) = fixture_accounts_a();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let now = Utc::now();

        // Add consolidated snapshot of same accounts + category total + repeated snapshot
        let agg_snap = WealthSnapshotRecord {
            snapshot_id: "snap_agg".into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            as_of_date: as_of,
            holdings_as_of_date: None,
            source_kind: ImportSourceKind::Csv,
            data_shape: ImportDataShape::DatedAccountBalances,
            source_label: "Consolidated summary".into(),
            snapshot_scope: SnapshotScope::ConsolidatedAggregate,
            items: vec![SnapshotItem {
                item_id: "agg_1".into(),
                account_id: None,
                name: "Total Net Worth Control".into(),
                account_kind: WealthAccountKind::BankCash,
                entity_scope: EntityScope::Household,
                member_label: None,
                currency: "JPY".into(),
                is_liability: false,
                is_future_commitment: false,
                units: None,
                quote_basis: QuoteBasis::ValueOnly,
                unit_price: None,
                reported_value: Some(2_350_000.0),
                ticker: None,
                liquidity_tier: None,
                risk_modeled: Some(false),
                source_lineage: SourceLineage {
                    is_aggregate_total: true,
                    ..Default::default()
                },
                valuation_as_of: Some(as_of),
                tags: vec![],
            }],
            control_totals: vec![],
            fx_rates_per_usd: IndexMap::new(),
            input_digest: None,
            replaces_snapshot_id: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        let dup_snap = WealthSnapshotRecord {
            snapshot_id: "snap_dup".into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            as_of_date: as_of,
            holdings_as_of_date: None,
            source_kind: ImportSourceKind::Csv,
            data_shape: ImportDataShape::DatedAccountBalances,
            source_label: "Repeated itemized file".into(),
            snapshot_scope: SnapshotScope::AccountItemized,
            items: vec![SnapshotItem {
                item_id: "dup_cash".into(),
                account_id: Some("acct_jpy_cash".into()),
                name: "JPY Bank Cash".into(),
                account_kind: WealthAccountKind::BankCash,
                entity_scope: EntityScope::Household,
                member_label: None,
                currency: "JPY".into(),
                is_liability: false,
                is_future_commitment: false,
                units: None,
                quote_basis: QuoteBasis::FaceValue,
                unit_price: None,
                reported_value: Some(1_200_000.0),
                ticker: None,
                liquidity_tier: Some(WealthLiquidityTier::ImmediateCash),
                risk_modeled: Some(false),
                source_lineage: SourceLineage {
                    external_account_key: Some("acct_jpy_cash".into()),
                    ..Default::default()
                },
                valuation_as_of: Some(as_of),
                tags: vec!["tag_a".into(), "tag_b".into()],
            }],
            control_totals: vec![],
            fx_rates_per_usd: IndexMap::new(),
            input_digest: None,
            replaces_snapshot_id: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };

        let bs_overlap = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[agg_snap.clone(), dup_snap.clone()],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });
        // Totals from A must remain unchanged
        assert_eq!(bs_overlap.gross_assets, 2_470_000.0);
        assert_eq!(bs_overlap.liabilities, 120_000.0);
        assert_eq!(bs_overlap.net_worth, 2_350_000.0);
        assert!(!bs_overlap.exclusions.is_empty());

        // Add independently held second lot of the same ticker (10 shares @ USD 50 = JPY 75,000)
        let mut lot2 = mk_acct(
            "acct_usd_eq_lot2",
            "Global Equity Lot 2",
            WealthAccountKind::Equity,
            "USD",
            Some(10.0),
            QuoteBasis::PerUnit,
            Some(50.0),
            None,
            WealthLiquidityTier::Marketable,
            true,
        );
        lot2.source_lineage.lot_key = Some("lot_2".into());
        accts.push(lot2);

        // Add position lacking both price and reported value -> unknown count increases
        accts.push(mk_acct(
            "acct_unpriced",
            "Unpriced Private Fund",
            WealthAccountKind::ManualAsset,
            "USD",
            Some(25.0),
            QuoteBasis::PerUnit,
            None,
            None,
            WealthLiquidityTier::Illiquid,
            false,
        ));

        let bs_after = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[agg_snap, dup_snap],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });
        assert_eq!(bs_after.gross_assets, 2_545_000.0);
        assert_eq!(bs_after.unknown_value_count, 1);
        assert!(!bs_after.data_complete);
        assert!(bs_after.subtotal_label.contains("Known subtotal"));
    }

    #[test]
    fn scenario_c_compounded_equity_and_fx_stress_exact() {
        let hh = fixture_household();
        let fx = fixture_fx_a();
        let (accts, reserves) = fixture_accounts_a();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let bs = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });

        let mut pair_shocks = IndexMap::new();
        pair_shocks.insert("USDJPY".into(), -0.10);
        let spec = HouseholdStressSpec {
            name: Some("Equity -20% + USD/JPY -10%".into()),
            equity_price_shock_pct: -0.20,
            fx_pair_shocks_pct: pair_shocks,
            ..Default::default()
        };

        let stressed = run_household_stress(&bs, &[], None, &spec, &fx, as_of);
        let eq = stressed
            .position_impacts
            .iter()
            .find(|p| p.item_id == "acct_usd_eq")
            .unwrap();
        assert_eq!(eq.baseline_reporting, 750_000.0);
        assert_eq!(eq.stressed_reporting, 540_000.0);
        assert_eq!(eq.total_change_reporting, -210_000.0);
        assert_eq!(eq.price_effect_reporting, -150_000.0);
        assert_eq!(eq.fx_effect_reporting, -75_000.0);
        assert_eq!(eq.compounded_interaction_reporting, 15_000.0);

        assert_eq!(stressed.net_worth_change, -210_000.0);
        assert_eq!(stressed.stressed_net_worth, 2_140_000.0);

        // Pension stays on balance sheet outside direct equity risk coverage
        let pension = stressed
            .position_impacts
            .iter()
            .find(|p| p.item_id == "acct_pension")
            .unwrap();
        assert_eq!(pension.stressed_reporting, 300_000.0);
        assert!(!pension.risk_covered);
        assert!(stressed
            .reconciliation
            .unmodeled_item_ids
            .contains(&"acct_pension".to_string()));
    }

    #[test]
    fn scenario_d_native_currency_goal_funding_and_single_allocation_exact() {
        let hh = fixture_household();
        let fx = fixture_fx_a();
        let (accts, reserves) = fixture_accounts_a();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let now = Utc::now();

        let goal1 = FinancialGoalRecord {
            goal_id: "goal_sgd_primary".into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            name: "SGD Relocation Deposit".into(),
            goal_kind: GoalKind::Relocation,
            target_amount: 5_000.0,
            currency: "SGD".into(),
            deadline_date: Some(add_months(as_of, 6)),
            recurring_cadence: None,
            priority: 1,
            inflation_indexed: false,
            inflation_rate_override: None,
            eligible_account_ids: vec!["acct_sgd_cash".into()],
            reserved_account_ids: vec!["acct_sgd_cash".into()],
            reserved_amount_override: None,
            contribution_rule: GoalContributionRule {
                monthly_amount: 0.0,
                source_currency: "SGD".into(),
                allow_fx_conversion: false,
                expected_annual_return: Some(0.0),
            },
            allow_restricted_assets_after: None,
            funding_restrictions: vec!["no_fx_conversion".into()],
            home_purchase_plan: None,
            notes: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        let goal2 = FinancialGoalRecord {
            goal_id: "goal_sgd_second".into(),
            name: "Second SGD Target".into(),
            priority: 2,
            reserved_account_ids: vec!["acct_sgd_cash".into()],
            ..goal1.clone()
        };

        let bs = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[goal1.clone(), goal2.clone()],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });

        let summary = evaluate_goals(
            &bs,
            &[goal1, goal2],
            &PlanningAssumptions::default(),
            None,
            &fx,
            as_of,
        );
        let g1 = summary
            .assessments
            .iter()
            .find(|a| a.goal_id == "goal_sgd_primary")
            .unwrap();
        assert_eq!(g1.allocated_today_native, 2_000.0);
        assert_eq!(g1.native_coverage_pct, 40.0);
        assert_eq!(g1.uncovered_gap_today_native, 3_000.0);
        assert_eq!(g1.required_monthly_contribution_native, Some(500.0));
        assert_eq!(g1.uncovered_gap_today_reporting, Some(330_000.0));
        assert!(!g1.funding_constraints.is_empty());

        // Same SGD 2,000 must NOT also fund the second goal
        let g2 = summary
            .assessments
            .iter()
            .find(|a| a.goal_id == "goal_sgd_second")
            .unwrap();
        assert_eq!(g2.allocated_today_native, 0.0);
        assert!(!summary.conflicts.is_empty());
    }

    #[test]
    fn scenario_e_cashflow_accounting_card_settlement_transfer_and_summary_dedup() {
        let fx = fixture_fx_a();
        let now = Utc::now();
        let d = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let mk_cf = |id: &str, kind: CashflowKind, amt: f64, summary: bool| CashflowEntryRecord {
            entry_id: id.into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            date: d,
            entity_scope: EntityScope::Household,
            kind,
            amount: amt,
            currency: "JPY".into(),
            account_id: None,
            counterparty_account_id: None,
            category: "General".into(),
            essential: true,
            description: None,
            is_summary_row: summary,
            period_month: Some("2026-11".into()),
            fee_amount: 0.0,
            fx_rate_at_tx: None,
            linked_expense_entry_id: None,
            splits: vec![],
            review_status: ReviewStatus::Confirmed,
            dedup_key: None,
            source_label: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };

        let entries = vec![
            mk_cf("cf_inc", CashflowKind::TakeHomeIncome, 400_000.0, false),
            mk_cf("cf_card_buy", CashflowKind::CardPurchase, 60_000.0, false),
            mk_cf("cf_card_pay", CashflowKind::CardSettlement, 60_000.0, false),
            mk_cf("cf_xfer", CashflowKind::InternalTransfer, 100_000.0, false),
            // Overlapping monthly summary row for the same month must NOT double spending
            mk_cf("cf_sum_overlap", CashflowKind::Expense, 60_000.0, true),
        ];

        let out = analyze_cashflows(
            "hh_synth",
            &entries,
            &fx,
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(),
            "JPY",
            EntityViewMode::HouseholdOnly,
        );
        assert_eq!(out.months.len(), 1);
        let m = &out.months[0];
        assert_eq!(m.income, 400_000.0);
        assert_eq!(m.actual_spending, 60_000.0);
        assert_eq!(m.economic_saving, 340_000.0);
        assert!((m.saving_rate.unwrap() - 0.85).abs() < 1e-9);
        assert_eq!(m.closing_card_debt_delta, 0.0);
        assert_eq!(m.summary_rows_ignored_due_to_itemized, 1);
    }

    #[test]
    fn scenario_f_zero_vol_mc_matches_deterministic_and_seed_is_reproducible() {
        let hh = fixture_household();
        let fx = fixture_fx_a();
        let (accts, reserves) = fixture_accounts_a();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let now = Utc::now();

        let bs = compute_household_balance_sheet(&BalanceSheetInput {
            household: &hh,
            accounts: &accts,
            snapshots: &[],
            linked_positions: &[],
            reserves: &reserves,
            goals: &[],
            fx_per_usd: &fx,
            as_of_date: as_of,
            reporting_currency: "JPY",
            entity_view: EntityViewMode::HouseholdOnly,
            stale_days_threshold: 30,
        });

        let mut inc = IndexMap::new();
        inc.insert("JPY".into(), 450_000.0);
        let mut ess = IndexMap::new();
        ess.insert("JPY".into(), 250_000.0);

        let zero_vol_assump = PlanningAssumptions {
            expected_equity_return: 0.05,
            expected_equity_vol: 0.0,
            expected_bond_return: 0.02,
            expected_bond_vol: 0.0,
            expected_cash_return: 0.005,
            annual_fx_vol: 0.0,
            annual_inflation_rate: 0.02,
            annual_fee_rate: 0.001,
            annual_tax_drag: 0.0,
            ..Default::default()
        };
        let plan = WealthPlanRecord {
            plan_id: "plan_det".into(),
            owner_id: "admin".into(),
            household_id: "hh_synth".into(),
            name: "Baseline Plan".into(),
            version: 1,
            is_active: true,
            reporting_currency: "JPY".into(),
            assumptions: zero_vol_assump,
            events: vec![],
            goal_priority_overrides: IndexMap::new(),
            goal_contribution_overrides: IndexMap::new(),
            monthly_income_by_currency: inc,
            monthly_essential_expense_by_currency: ess,
            monthly_discretionary_expense_by_currency: IndexMap::new(),
            monthly_business_distribution_by_currency: IndexMap::new(),
            notes: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };

        let det = run_deterministic_projection(&bs, &[], &plan, &fx, as_of, 60);
        let mc_zero = run_long_horizon_monte_carlo(
            &bs,
            &[],
            &plan,
            None,
            &MonteCarloConfig {
                horizon_months: 60,
                num_paths: 100,
                batch_size: 100,
                seed: 777,
                ..Default::default()
            },
            &fx,
            as_of,
            None,
        )
        .unwrap();

        assert_eq!(
            mc_zero.terminal_net_worth_p10_nominal,
            det.terminal_net_worth_nominal
        );
        assert_eq!(
            mc_zero.terminal_net_worth_p50_nominal,
            det.terminal_net_worth_nominal
        );
        assert_eq!(
            mc_zero.terminal_net_worth_p90_nominal,
            det.terminal_net_worth_nominal
        );
        assert!(mc_zero.max_deterministic_deviation.unwrap() <= 1e-6);

        // Non-zero vol seed reproducibility
        let mut plan_vol = plan;
        plan_vol.assumptions.expected_equity_vol = 0.16;
        plan_vol.assumptions.expected_bond_vol = 0.06;
        plan_vol.assumptions.annual_fx_vol = 0.10;
        let cfg = MonteCarloConfig {
            horizon_months: 120,
            num_paths: 250,
            batch_size: 100,
            seed: 4242,
            ..Default::default()
        };
        let r1 = run_long_horizon_monte_carlo(&bs, &[], &plan_vol, None, &cfg, &fx, as_of, None)
            .unwrap();
        let r2 = run_long_horizon_monte_carlo(&bs, &[], &plan_vol, None, &cfg, &fx, as_of, None)
            .unwrap();
        assert_eq!(
            r1.terminal_net_worth_p10_nominal,
            r2.terminal_net_worth_p10_nominal
        );
        assert_eq!(
            r1.terminal_net_worth_p50_nominal,
            r2.terminal_net_worth_p50_nominal
        );
        assert_eq!(
            r1.terminal_net_worth_p90_nominal,
            r2.terminal_net_worth_p90_nominal
        );
        assert!(r1.terminal_net_worth_p90_nominal > r1.terminal_net_worth_p10_nominal);
    }
}
