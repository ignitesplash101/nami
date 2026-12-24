use super::*;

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
        let mut net_investment = 0.0_f64;

        for entry in month_entries {
            if has_itemized && entry.is_summary_row {
                ignored_summaries += 1;
                continue;
            }
            // The recorded rate names no direction or target currency, so it is trusted only
            // when it is close to the market rate for this conversion.
            let market = fx_rate_between(&entry.currency, &rep_ccy, fx_per_usd);
            let recorded = entry.fx_rate_at_tx.filter(|r| {
                !entry.currency.eq_ignore_ascii_case(&rep_ccy)
                    && market.is_some_and(|m| (0.5..=2.0).contains(&(r / m)))
            });
            let Some(rate) = recorded.or(market) else {
                month_warnings.push(format!(
                    "Missing FX rate {} -> {} for cashflow '{}'; skipped from totals.",
                    entry.currency, rep_ccy, entry.entry_id
                ));
                continue;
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
                        net_investment += amt;
                        if fee_rep > 0.0 {
                            transfer_fees += fee_rep;
                            actual_spending += fee_rep;
                            normalized_spending += fee_rep;
                        }
                    }
                    CashflowKind::InvestmentSell => {
                        liquid_cash_movement += (amt - fee_rep).max(0.0);
                        net_investment -= amt;
                        if fee_rep > 0.0 {
                            transfer_fees += fee_rep;
                            actual_spending += fee_rep;
                            normalized_spending += fee_rep;
                        }
                    }
                    CashflowKind::Reimbursement => {
                        reimbursements += amt;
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

        let actual_spending = (actual_spending - reimbursements).max(0.0);
        let normalized_spending = (normalized_spending - reimbursements).max(0.0);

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
            net_investment: round_currency(net_investment, &rep_ccy),
            saving_rate,
            saving_rate_denominator: denom_label,
            data_detail_status: detail_status,
            summary_rows_ignored_due_to_itemized: ignored_summaries,
            warnings: month_warnings,
        });
    }

    let averaged = months_to_average(&months_out, as_of_date);
    if averaged.len() < months_out.len() {
        warnings.push(format!(
            "{} is not over yet, so it is left out of the monthly averages.",
            as_of_date.format("%Y-%m")
        ));
    }
    let n = averaged.len() as f64;
    let (avg_inc, avg_act, avg_norm, avg_ess, avg_sav, overall_sr) = if n > 0.0 {
        let sum_inc: f64 = averaged.iter().map(|m| m.income).sum();
        let sum_act: f64 = averaged.iter().map(|m| m.actual_spending).sum();
        let sum_norm: f64 = averaged.iter().map(|m| m.normalized_spending).sum();
        let sum_ess: f64 = averaged.iter().map(|m| m.essential_spending).sum();
        let sum_sav: f64 = averaged.iter().map(|m| m.economic_saving).sum();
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

/// Months fit for an average: the month still in progress counts only when there is no full one.
fn months_to_average(
    months: &[CashflowMonthlySummary],
    as_of_date: NaiveDate,
) -> Vec<&CashflowMonthlySummary> {
    let current = as_of_date.format("%Y-%m").to_string();
    let month_over = as_of_date
        .succ_opt()
        .is_some_and(|next| next.month() != as_of_date.month());
    let full: Vec<_> = months
        .iter()
        .filter(|m| month_over || m.month < current)
        .collect();
    if full.is_empty() {
        months.iter().collect()
    } else {
        full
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

    // Income and spending come from the plan when it has any, else from saved bills, else from
    // the recorded history.
    let plan_with_flows = plan.filter(|p| has_monthly_flows(p));
    let bills: Vec<&RecurringCommitmentRecord> = commitments
        .iter()
        .filter(|c| !c.archived && c.end_date.is_none_or(|end| end > as_of_date))
        .collect();
    let use_bills = plan_with_flows.is_none() && !bills.is_empty();
    // A loan repaid through a saved bill must not be charged a second time from its own terms.
    let billed_loans: HashSet<&str> = bills
        .iter()
        .filter(|c| use_bills && is_outflow_kind(c.kind))
        .filter_map(|c| c.account_id.as_deref())
        .collect();
    let is_billed =
        |i: &BalanceSheetInclusion| billed_loans.iter().any(|id| belongs_to_account(i, id));
    let mut loans = LoanBook::open(balance_sheet, fx_per_usd, |i| {
        i.loan_terms.is_some() && !is_billed(i)
    });
    let monthly_debt_service = loans.clone().pay_month(add_months(as_of_date, 1));
    let unpaid_loans: Vec<&str> = balance_sheet
        .inclusions
        .iter()
        .filter(|i| {
            i.is_liability
                && i.loan_terms.is_none()
                && i.account_kind != WealthAccountKind::CreditCard
                && !is_billed(i)
        })
        .map(|i| i.name.as_str())
        .collect();
    if !unpaid_loans.is_empty() {
        warnings.push(format!(
            "No repayment terms or linked bill are saved for {}; its loan payments are missing from this runway.",
            unpaid_loans.join(", ")
        ));
    }

    let mut unconverted: BTreeSet<String> = BTreeSet::new();
    let mut in_reporting = |amount: f64, currency: &str| {
        fx_rate_between(currency, &rep_ccy, fx_per_usd).map_or_else(
            || {
                unconverted.insert(currency.to_ascii_uppercase());
                0.0
            },
            |rate| amount * rate,
        )
    };
    let plan_essential: f64 = plan_with_flows.map_or(0.0, |p| {
        p.monthly_essential_expense_by_currency
            .iter()
            .map(|(c, amount)| in_reporting(*amount, c))
            .sum()
    });
    let bills_essential: f64 = bills
        .iter()
        .filter(|c| is_outflow_kind(c.kind))
        .filter(|c| {
            c.essential
                || c.account_id.as_deref().is_some_and(|id| {
                    balance_sheet
                        .inclusions
                        .iter()
                        .any(|i| i.is_liability && belongs_to_account(i, id))
                })
        })
        .map(|c| in_reporting(cadence_to_monthly(c.amount, c.cadence), &c.currency))
        .sum();
    if !unconverted.is_empty() {
        warnings.push(format!(
            "No FX rate to {rep_ccy} is available for {}; those expenses are missing from the essential burn.",
            unconverted.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    // Recorded spending already contains the interest part of loan payments.
    let recorded_interest = {
        let months = months_to_average(&cashflow_analysis.months, as_of_date);
        let total: f64 = months.iter().map(|m| m.loan_interest_expense).sum();
        (total / months.len().max(1) as f64).min(monthly_debt_service)
    };
    let history_essential = (!cashflow_analysis.months.is_empty())
        .then_some(cashflow_analysis.average_essential_spending - recorded_interest);

    let monthly_essential_burn = [plan_essential, bills_essential]
        .into_iter()
        .find(|essential| *essential > 0.0)
        .or(history_essential)
        .map(|essential| round_currency(essential + monthly_debt_service, &rep_ccy));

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

    let mut recurring_change: BTreeMap<String, f64> = BTreeMap::new();
    for step in 1..=horizon {
        let since = add_months(as_of_date, step - 1);
        let month_date = add_months(as_of_date, step);
        let mut month_in_by_ccy: BTreeMap<String, f64> = BTreeMap::new();
        let mut month_out_by_ccy: BTreeMap<String, f64> = BTreeMap::new();

        if let Some(p) = plan_with_flows {
            for (c, amount) in p
                .monthly_income_by_currency
                .iter()
                .chain(&p.monthly_business_distribution_by_currency)
            {
                *month_in_by_ccy.entry(c.to_ascii_uppercase()).or_insert(0.0) += *amount;
            }
            for (c, amount) in p
                .monthly_essential_expense_by_currency
                .iter()
                .chain(&p.monthly_discretionary_expense_by_currency)
            {
                *month_out_by_ccy
                    .entry(c.to_ascii_uppercase())
                    .or_insert(0.0) += *amount;
            }
        } else if use_bills {
            for bill in &bills {
                let by_ccy = if is_inflow_kind(bill.kind) {
                    &mut month_in_by_ccy
                } else if is_outflow_kind(bill.kind) {
                    &mut month_out_by_ccy
                } else {
                    continue;
                };
                let due = payments_due(bill, since, month_date);
                *by_ccy
                    .entry(bill.currency.to_ascii_uppercase())
                    .or_insert(0.0) += bill.amount.abs() * f64::from(due);
            }
        } else if !cashflow_analysis.months.is_empty() {
            *month_in_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) +=
                cashflow_analysis.average_monthly_income;
            *month_out_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) +=
                cashflow_analysis.average_actual_spending - recorded_interest;
        }

        for ev in plan.iter().flat_map(|p| &p.events) {
            if monthly_step_for(as_of_date, ev.date) != Some(step) {
                continue;
            }
            let ccy = ev.currency.to_ascii_uppercase();
            match ev.kind {
                TimelineEventKind::SalaryChange | TimelineEventKind::BusinessIncomeChange => {
                    *recurring_change.entry(ccy).or_insert(0.0) += ev.amount;
                }
                TimelineEventKind::HousingSupportLoss => {
                    *recurring_change.entry(ccy).or_insert(0.0) -= ev.amount.abs();
                }
                TimelineEventKind::OneOffExpense
                | TimelineEventKind::GoalInstallment
                | TimelineEventKind::TaxPayment
                | TimelineEventKind::Relocation => {
                    *month_out_by_ccy.entry(ccy).or_insert(0.0) += ev.amount.abs();
                }
                TimelineEventKind::OneOffInflow | TimelineEventKind::Bonus => {
                    *month_in_by_ccy.entry(ccy).or_insert(0.0) += ev.amount.abs();
                }
                TimelineEventKind::RateReset => {
                    if let Some(apr) = ev.new_apr {
                        loans.reset_rate(ev.target_account_id.as_deref(), apr);
                    }
                }
                TimelineEventKind::MortgageDrawdown => {
                    if let Some(rate) = fx_rate_between(&ccy, &rep_ccy, fx_per_usd) {
                        loans.draw_mortgage(ev.amount.abs() * rate, ev.new_apr);
                    }
                }
                // Moving money into goals or investments is not part of the cash calendar.
                TimelineEventKind::ContributionChange => {}
            }
        }
        for (ccy, change) in &recurring_change {
            let income = month_in_by_ccy.entry(ccy.clone()).or_insert(0.0);
            *income += change;
            if *income < 0.0 {
                *month_out_by_ccy.entry(ccy.clone()).or_insert(0.0) -= *income;
                *income = 0.0;
            }
        }

        let debt_service = loans.pay_month(month_date);
        if debt_service > 0.0 {
            *month_out_by_ccy.entry(rep_ccy.clone()).or_insert(0.0) += debt_service;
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
    } else if plan_with_flows.is_none() && !use_bills && cashflow_analysis.months.is_empty() {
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

pub(super) fn is_inflow_kind(kind: CashflowKind) -> bool {
    matches!(
        kind,
        CashflowKind::TakeHomeIncome
            | CashflowKind::OwnerDistribution
            | CashflowKind::Reimbursement
    )
}

pub(super) fn is_outflow_kind(kind: CashflowKind) -> bool {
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

pub(super) fn cadence_to_monthly(amount: f64, cadence: RecurrenceCadence) -> f64 {
    match cadence {
        RecurrenceCadence::Monthly => amount.abs(),
        RecurrenceCadence::Quarterly => amount.abs() / 3.0,
        RecurrenceCadence::Semiannual => amount.abs() / 6.0,
        RecurrenceCadence::Annual => amount.abs() / 12.0,
        RecurrenceCadence::OneOff => 0.0,
    }
}

/// Payments of a bill dated after `since` and no later than `until`. A first due day that falls
/// before the start date is paid on the start date.
fn payments_due(bill: &RecurringCommitmentRecord, since: NaiveDate, until: NaiveDate) -> u32 {
    let every = match bill.cadence {
        RecurrenceCadence::Monthly => 1,
        RecurrenceCadence::Quarterly => 3,
        RecurrenceCadence::Semiannual => 6,
        RecurrenceCadence::Annual => 12,
        RecurrenceCadence::OneOff => {
            return u32::from(bill.start_date > since && bill.start_date <= until);
        }
    };
    let first_month = bill.start_date.with_day(1).unwrap_or(bill.start_date);
    let mut due = 0;
    for payment in 0.. {
        let month = add_months(first_month, payment * every);
        if month > until {
            break;
        }
        let day = bill
            .day_of_month
            .clamp(1, days_in_month(month.year(), month.month()));
        let date = month.with_day(day).unwrap_or(month).max(bill.start_date);
        if date > since && date <= until && bill.end_date.is_none_or(|end| date <= end) {
            due += 1;
        }
    }
    due
}

/// Whether a plan states any monthly income or spending.
pub(super) fn has_monthly_flows(plan: &WealthPlanRecord) -> bool {
    [
        &plan.monthly_income_by_currency,
        &plan.monthly_business_distribution_by_currency,
        &plan.monthly_essential_expense_by_currency,
        &plan.monthly_discretionary_expense_by_currency,
    ]
    .iter()
    .any(|flows| flows.values().any(|amount| amount.abs() > 1e-9))
}
