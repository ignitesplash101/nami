use super::*;

// ============================================================================
// 1. Reconciled Household Balance Sheet & Deduplication
// ============================================================================

#[derive(Debug, Clone)]
pub(super) struct CandidateLine {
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
    loan_terms: Option<MortgageTerms>,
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

pub(super) fn balance_sheet_definitions(reporting_currency: &str) -> Vec<MeasureDefinition> {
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

pub(super) fn canonical_key_for_account(a: &WealthAccountRecord) -> String {
    if let (Some(pid), Some(pos_id)) = (
        a.source_lineage.linked_portfolio_id.as_deref(),
        a.source_lineage.linked_position_id.as_deref(),
    ) {
        return linked_position_key(pid, pos_id, None);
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

fn linked_position_key(portfolio_id: &str, position_id: &str, lot: Option<&str>) -> String {
    match lot.filter(|l| !l.is_empty()) {
        Some(lot) => format!("portfolio::{portfolio_id}::{position_id}::{lot}"),
        None => format!("portfolio::{portfolio_id}::{position_id}"),
    }
}

pub(super) fn canonical_key_for_linked(item: &LinkedPortfolioItem) -> String {
    linked_position_key(
        &item.portfolio_id,
        &item.position_id,
        item.lot_key.as_deref(),
    )
}

fn canonical_key_for_snapshot_item(item: &SnapshotItem) -> String {
    let lineage = &item.source_lineage;
    if let (Some(pid), Some(pos_id)) = (
        lineage.linked_portfolio_id.as_deref(),
        lineage.linked_position_id.as_deref(),
    ) {
        return linked_position_key(pid, pos_id, None);
    }
    let lot = lineage.lot_key.as_deref().unwrap_or("");
    if let Some(ext) = lineage
        .external_account_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        format!("external::{ext}::{lot}")
    } else if let Some(aid) = item.account_id.as_deref() {
        format!("account::{aid}::{lot}")
    } else {
        format!("snap_item::{}", item.item_id)
    }
}

/// Repayment terms on `as_of_date`, in the loan's own currency, with the monthly payment worked
/// out. A rate change that has already happened is the current rate.
fn loan_terms_in_force(
    account: &WealthAccountRecord,
    as_of_date: NaiveDate,
) -> Option<MortgageTerms> {
    let mut terms = account.mortgage_terms.clone()?;
    if let Some(apr) = terms
        .rate_reset_apr
        .filter(|_| terms.rate_reset_date.is_some_and(|d| d <= as_of_date))
    {
        terms.interest_rate_apr = apr;
        terms.rate_reset_date = None;
        terms.rate_reset_apr = None;
    }
    terms.monthly_payment = Some(terms.monthly_payment.unwrap_or_else(|| {
        monthly_mortgage_payment(
            account.native_valuation().unwrap_or(0.0),
            terms.interest_rate_apr,
            terms.remaining_months.unwrap_or(240),
        )
    }));
    Some(terms)
}

/// Whether a balance sheet line is, or is part of, the account named by a goal, bill or event.
pub(super) fn belongs_to_account(line: &BalanceSheetInclusion, id: &str) -> bool {
    line.item_id == id || line.account_id.as_deref() == Some(id)
}

/// Label of the headline total, which must say when known parts of the household are missing.
fn subtotal_label(unknown_value_count: usize) -> String {
    if unknown_value_count == 0 {
        "Reconciled total".to_string()
    } else {
        format!("Known subtotal ({unknown_value_count} item(s) missing valuation or FX)")
    }
}

/// Record holdings that could not be read at all, so the totals are never presented as complete.
pub fn mark_unresolved_sources(sheet: &mut HouseholdBalanceSheet, unresolved: usize) {
    if unresolved == 0 {
        return;
    }
    sheet.unknown_value_count += unresolved;
    sheet.data_complete = false;
    sheet.subtotal_label = subtotal_label(sheet.unknown_value_count);
}

/// Lines that share one canonical identity and come from one source record: an account, a linked
/// position, or the items one snapshot reports for the same account.
type CandidateGroup = Vec<CandidateLine>;

fn insert_or_supersede(
    selected: &mut IndexMap<String, CandidateGroup>,
    cand: CandidateGroup,
    exclusions: &mut Vec<BalanceSheetExclusion>,
) {
    let Some(first) = cand.first() else { return };
    let key = first.canonical_key.clone();
    let Some(existing) = selected.get(&key).and_then(|group| group.first()) else {
        selected.insert(key, cand);
        return;
    };
    // On the same date an itemised account is more precise than the single line kept for it.
    let rank = |group: &CandidateGroup| (group.len() > 1, group[0].priority_rank);
    let replace = match (first.valuation_as_of, existing.valuation_as_of) {
        (Some(cd), Some(ed)) => cd > ed || (cd == ed && rank(&cand) > rank(&selected[&key])),
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => rank(&cand) > rank(&selected[&key]),
    };
    let (kept_id, reason_code, dropped) = if replace {
        let kept_id = first.item_id.clone();
        let dropped = selected.insert(key.clone(), cand).unwrap_or_default();
        (kept_id, "superseded_snapshot", dropped)
    } else {
        (existing.item_id.clone(), "duplicate_or_superseded", cand)
    };
    for line in dropped {
        exclusions.push(BalanceSheetExclusion {
            item_id: line.item_id,
            name: line.name,
            currency: line.currency,
            native_value: line.native_value,
            reason_code: reason_code.into(),
            explanation: format!(
                "Already represented by the newer or higher-precedence record '{kept_id}' for canonical key '{key}'."
            ),
        });
    }
}

/// Compute a reconciled, deduplicated, explainable household balance sheet as of `as_of_date`.
pub fn compute_household_balance_sheet(input: &BalanceSheetInput<'_>) -> HouseholdBalanceSheet {
    let rep_ccy = input.reporting_currency.trim().to_ascii_uppercase();
    let mut exclusions: Vec<BalanceSheetExclusion> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut control_totals_raw: Vec<nami_core::personal_wealth::ControlTotalEntry> = Vec::new();

    // canonical_key -> selected lines (keeping latest valuation_as_of <= as_of_date)
    let mut selected: IndexMap<String, CandidateGroup> = IndexMap::new();
    let mut used_snapshot_ids: Vec<String> = Vec::new();
    let mut future_commitments_total = 0.0_f64;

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
            loan_terms: loan_terms_in_force(acct, input.as_of_date),
            lot_key: acct.source_lineage.lot_key.clone(),
            tags: acct.tags.clone(),
            priority_rank: 2,
        };
        insert_or_supersede(&mut selected, vec![cand], &mut exclusions);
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
            loan_terms: None,
            lot_key: lp.lot_key.clone(),
            tags: lp.tags.clone(),
            priority_rank: 3,
        };
        insert_or_supersede(&mut selected, vec![cand], &mut exclusions);
    }

    // 3. Dated snapshots (strictly <= as_of_date, sorted oldest -> newest so newer supersedes older)
    let mut ordered_snaps: Vec<&WealthSnapshotRecord> =
        input.snapshots.iter().filter(|s| !s.archived).collect();
    ordered_snaps.sort_by_key(|s| (s.as_of_date, s.created_at));

    let account_by_id: HashMap<&str, &WealthAccountRecord> = input
        .accounts
        .iter()
        .map(|a| (a.account_id.as_str(), a))
        .collect();
    let (archived, active): (Vec<_>, Vec<_>) = input.accounts.iter().partition(|a| a.archived);
    let account_by_key: HashMap<String, &WealthAccountRecord> = archived
        .into_iter()
        .chain(active)
        .map(|a| (canonical_key_for_account(a), a))
        .collect();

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

        let mut groups: IndexMap<String, CandidateGroup> = IndexMap::new();
        for item in &snap.items {
            let own_key = canonical_key_for_snapshot_item(item);
            let account = item
                .account_id
                .as_deref()
                .and_then(|id| account_by_id.get(id))
                .or_else(|| account_by_key.get(&own_key))
                .copied();
            let entity_scope = account.map_or(item.entity_scope, |a| a.entity_scope);
            if !input.entity_view.matches(entity_scope) {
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

            if account.is_some_and(|a| a.archived) {
                exclusions.push(BalanceSheetExclusion {
                    item_id: item.item_id.clone(),
                    name: item.name.clone(),
                    currency: item.currency.clone(),
                    native_value: item.reported_value,
                    reason_code: "archived".into(),
                    explanation: "Dated balance of an archived account excluded.".into(),
                });
                continue;
            }

            let is_liab = item.is_liability
                || item.account_kind.is_default_liability()
                || account.is_some_and(|a| a.effective_is_liability());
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

            let cand = CandidateLine {
                canonical_key: account.map_or(own_key, canonical_key_for_account),
                item_id: item.item_id.clone(),
                name: item.name.clone(),
                ticker: item.ticker.clone(),
                account_kind: item.account_kind,
                entity_scope,
                member_label: item
                    .member_label
                    .clone()
                    .or_else(|| account.and_then(|a| a.member_label.clone())),
                currency: item.currency.to_ascii_uppercase(),
                is_liability: is_liab,
                units: item.units,
                quote_basis: item.quote_basis,
                unit_price: item.unit_price,
                native_value: native_val,
                value_only: item.quote_basis == QuoteBasis::ValueOnly || item.units.is_none(),
                liquidity_tier: item
                    .liquidity_tier
                    .or(account.map(|a| a.liquidity_tier))
                    .unwrap_or_else(|| item.account_kind.default_liquidity()),
                risk_modeled: item
                    .risk_modeled
                    .or(account.map(|a| a.risk_modeled))
                    .unwrap_or(matches!(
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
                available_from_date: account.and_then(|a| a.available_from_date),
                maturity_date: account.and_then(|a| a.maturity_date),
                restrictions: account.map_or_else(Vec::new, |a| a.restrictions.clone()),
                loan_terms: account.and_then(|a| loan_terms_in_force(a, input.as_of_date)),
                lot_key: item.source_lineage.lot_key.clone(),
                tags: match account {
                    Some(a) if item.tags.is_empty() => a.tags.clone(),
                    _ => item.tags.clone(),
                },
                priority_rank: 1,
            };
            let group = groups.entry(cand.canonical_key.clone()).or_default();
            let repeated = group.iter().any(|line| {
                line.name == cand.name && line.ticker == cand.ticker && line.lot_key == cand.lot_key
            });
            if repeated {
                exclusions.push(BalanceSheetExclusion {
                    item_id: cand.item_id,
                    name: cand.name,
                    currency: cand.currency,
                    native_value: cand.native_value,
                    reason_code: "duplicate_or_superseded".into(),
                    explanation: "The same item appears more than once in this snapshot.".into(),
                });
            } else {
                group.push(cand);
            }
        }
        for (key, mut group) in groups {
            // A single line is the account itself, so goals, reserves and links that name the
            // account keep finding it.
            if let ([line], Some(account)) = (group.as_mut_slice(), account_by_key.get(&key)) {
                line.item_id = account.account_id.clone();
            }
            insert_or_supersede(&mut selected, group, &mut exclusions);
        }
    }

    // Detect ambiguous cross-source duplicates without silently merging
    let mut ambiguous_matches = Vec::new();
    let mut fingerprint_groups: HashMap<(String, String, i64), Vec<&CandidateLine>> =
        HashMap::new();
    for line in selected.values().flatten() {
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

    for (line, line_key) in selected.values().flat_map(|group| {
        group.iter().map(|line| {
            let own_key = if group.len() == 1 {
                line.canonical_key.clone()
            } else {
                format!(
                    "{}::{}::{}",
                    line.canonical_key,
                    line.name,
                    line.ticker.as_deref().unwrap_or("")
                )
            };
            (line, own_key)
        })
    }) {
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
                let payment = line.loan_terms.as_ref().and_then(|t| t.monthly_payment);
                if let (Some(payment), Some(rate)) = (payment, fx) {
                    monthly_debt_service += payment.max(0.0) * rate;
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
            "{line_key}:{}:{:?}:{:?}",
            line.currency, line.native_value, line.valuation_as_of
        ));

        inclusions.push(BalanceSheetInclusion {
            item_id: line.item_id.clone(),
            canonical_key: line_key,
            account_id: account_by_key
                .get(&line.canonical_key)
                .map(|a| a.account_id.clone()),
            name: line.name.clone(),
            ticker: line.ticker.clone(),
            account_kind: line.account_kind,
            entity_scope: line.entity_scope,
            member_label: line.member_label.clone(),
            currency: line.currency.clone(),
            loan_terms: line.loan_terms.clone().filter(|_| line.is_liability),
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
                        if belongs_to_account(inc, aid)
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
    let subtotal_label = subtotal_label(unknown_value_count);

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
        scope_label: format!(
            "{} ({})",
            input.household.name,
            match input.entity_view {
                EntityViewMode::HouseholdOnly => "household only",
                EntityViewMode::BusinessOnly => "business only",
                EntityViewMode::Combined => "household and business",
            }
        ),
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
