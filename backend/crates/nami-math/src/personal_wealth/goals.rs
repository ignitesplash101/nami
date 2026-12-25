use super::*;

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
    for row in &balance_sheet.liquidity_by_currency {
        let allocatable = (row.immediate_cash_native + row.near_cash_native
            - row.protected_reserves_native
            - row.card_settlement_set_aside_native)
            .max(0.0);
        liquid_pool_by_ccy.insert(row.currency.clone(), allocatable);
    }
    let mut reservable: Vec<(&BalanceSheetInclusion, f64)> = balance_sheet
        .inclusions
        .iter()
        .filter(|i| {
            !i.is_liability
                && matches!(
                    i.liquidity_tier,
                    WealthLiquidityTier::ImmediateCash
                        | WealthLiquidityTier::NearCash
                        | WealthLiquidityTier::Marketable
                )
        })
        .filter_map(|i| i.native_value.map(|v| (i, v.max(0.0))))
        .collect();

    // Sort active goals by effective priority (with optional plan overrides)
    let mut active_goals: Vec<&FinancialGoalRecord> =
        goals.iter().filter(|g| !g.archived).collect();
    active_goals.sort_by_key(|g| {
        let prio = plan
            .and_then(|p| p.goal_priority_overrides.get(&g.goal_id).copied())
            .unwrap_or(g.priority);
        (prio, g.deadline_date, g.goal_id.clone())
    });

    let inflated_target = |g: &FinancialGoalRecord| {
        let months = g.deadline_date.map_or(0, |d| months_between(as_of_date, d));
        let growth = if g.inflation_indexed {
            let rate = g
                .inflation_rate_override
                .unwrap_or(assumptions.annual_inflation_rate);
            (1.0 + rate).powf(f64::from(months) / 12.0)
        } else {
            1.0
        };
        round_currency(g.target_amount * growth, &g.currency.to_ascii_uppercase())
    };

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
            let target = inflated_target(g).max(0.0);
            for aid in &g.reserved_account_ids {
                let mut offered = 0.0_f64;
                let mut matched = false;
                for (line, remaining) in reservable
                    .iter_mut()
                    .filter(|(line, _)| line.currency == ccy && belongs_to_account(line, aid))
                {
                    matched = true;
                    offered += *remaining;
                    let mut take = remaining.min((target - claimed).max(0.0));
                    // Investments are sold for the goal; only cash comes out of the cash pool.
                    if line.liquidity_tier != WealthLiquidityTier::Marketable {
                        let pool = liquid_pool_by_ccy.entry(ccy.clone()).or_insert(0.0);
                        take = take.min(*pool);
                        *pool -= take;
                    }
                    *remaining -= take;
                    claimed += take;
                }
                if !matched {
                    conflicts.push(format!(
                        "Reserved account '{aid}' has no spendable {ccy} balance, so it adds nothing to goal '{}'.",
                        g.name
                    ));
                } else if offered <= 0.0 {
                    conflicts.push(format!(
                        "Reserved account '{aid}' for goal '{}' was already allocated to a higher-priority goal.",
                        g.name
                    ));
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

    let mut investments_left_out = false;
    for g in &active_goals {
        let ccy = g.currency.to_ascii_uppercase();
        let allow_fx = converts_currency(g);
        let prio = plan
            .and_then(|p| p.goal_priority_overrides.get(&g.goal_id).copied())
            .unwrap_or(g.priority);
        let months = g
            .deadline_date
            .map(|d| months_between(as_of_date, d))
            .unwrap_or(0);
        let infl_target = inflated_target(g);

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
            && !g.eligible_account_ids.is_empty()
        {
            // Only the listed accounts may pay, the goal's own currency first.
            let mut lines: Vec<_> = reservable
                .iter_mut()
                .filter(|(line, _)| {
                    g.eligible_account_ids
                        .iter()
                        .any(|id| belongs_to_account(line, id))
                })
                .collect();
            lines.sort_by_key(|(line, _)| line.currency != ccy);
            for (line, remaining) in lines {
                let foreign = line.currency != ccy;
                if foreign && !allow_fx {
                    continue;
                }
                let Some(rate) = fx_rate_between(&line.currency, &ccy, fx_per_usd) else {
                    continue;
                };
                let rate = if foreign { rate * spread_factor } else { 1.0 };
                let mut take = remaining.min((infl_target - allocated).max(0.0) / rate);
                if line.liquidity_tier != WealthLiquidityTier::Marketable {
                    let pool = liquid_pool_by_ccy
                        .entry(line.currency.clone())
                        .or_insert(0.0);
                    take = take.min(*pool);
                    *pool -= take;
                }
                *remaining -= take;
                allocated += take * rate;
                if foreign && take > 1e-6 {
                    fx_mismatch = true;
                    fx_mismatch_detail = Some(format!(
                        "Uses FX conversion from {} into {ccy}.",
                        line.currency
                    ));
                }
            }
        } else if still_needed > 1e-6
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
            if rem_need > 1e-6 && allow_fx {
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

        investments_left_out |= infl_target - allocated > 1e-6
            && g.reserved_account_ids.is_empty()
            && g.eligible_account_ids.is_empty();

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

        // A contribution is saved in its source currency; a plan override already is in the
        // goal's own currency.
        let rule = &g.contribution_rule;
        let source_ccy = rule.source_currency.trim().to_ascii_uppercase();
        let contribution_rate = if source_ccy == ccy {
            Some(1.0)
        } else if allow_fx {
            fx_rate_between(&source_ccy, &ccy, fx_per_usd).map(|r| r * spread_factor)
        } else {
            None
        };
        let planned_monthly = plan
            .and_then(|p| p.goal_contribution_overrides.get(&g.goal_id).copied())
            .unwrap_or_else(|| {
                if contribution_rate.is_none()
                    && rule.monthly_amount.abs() > 1e-9
                    && gap_today_native > 1e-6
                {
                    funding_constraints.push(if allow_fx {
                        format!("No FX rate {source_ccy} -> {ccy}: the monthly contribution is not counted.")
                    } else {
                        format!("The monthly contribution in {source_ccy} is not counted toward this {ccy} goal.")
                    });
                }
                rule.monthly_amount * contribution_rate.unwrap_or(0.0)
            });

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

        if gap_today_native > 1e-6 && !allow_fx {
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

    let investments: f64 = reservable
        .iter()
        .filter(|(line, _)| line.liquidity_tier == WealthLiquidityTier::Marketable)
        .filter_map(|(line, left)| {
            fx_rate_between(&line.currency, &rep_ccy, fx_per_usd).map(|rate| left * rate)
        })
        .sum();
    if investments_left_out && investments > 1e-6 {
        warnings.push(format!(
            "Funding today counts cash only. Investments worth {investments:.2} {rep_ccy} are left out unless a goal lists their account in eligible_account_ids; projections and simulations sell them when needed."
        ));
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

/// Whether money in another currency may pay for this goal.
fn converts_currency(goal: &FinancialGoalRecord) -> bool {
    goal.contribution_rule.allow_fx_conversion
        && !goal
            .funding_restrictions
            .iter()
            .any(|r| r.trim().eq_ignore_ascii_case("no_fx_conversion"))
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
