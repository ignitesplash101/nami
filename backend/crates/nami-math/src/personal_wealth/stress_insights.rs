use super::*;

// ============================================================================
// 6. Integrated Household Stress Engine (Scenario C + F)
// ============================================================================

/// Resolve currency shock vs `reporting_currency` from explicit currency shocks or pair shocks
/// (e.g. `USDJPY: -0.10` when reporting in `JPY` yields `-0.10` on `USD` assets).
pub(super) fn resolve_fx_shock_vs_reporting(
    item_ccy: &str,
    rep_ccy: &str,
    spec: &HouseholdStressSpec,
) -> f64 {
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

    let mut applied_ticker_shocks: HashSet<&str> = HashSet::new();
    let mut cash_fx_delta = 0.0_f64;
    let mut asset_delta = 0.0_f64;
    let mut liability_delta = 0.0_f64;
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
            let named = [
                Some(inc.item_id.as_str()),
                inc.account_id.as_deref(),
                inc.ticker.as_deref(),
                Some(inc.name.as_str()),
            ];
            named
                .into_iter()
                .flatten()
                .find_map(|name| {
                    spec.ticker_shocks_pct
                        .iter()
                        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name.trim()))
                })
                .map_or(spec.equity_price_shock_pct, |(key, shock)| {
                    applied_ticker_shocks.insert(key);
                    *shock
                })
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

        if inc.is_liability {
            liability_delta += stressed_rep - base_rep;
        } else {
            asset_delta += stressed_rep - base_rep;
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

    let unmatched: Vec<&str> = spec
        .ticker_shocks_pct
        .keys()
        .map(String::as_str)
        .filter(|key| !applied_ticker_shocks.contains(key))
        .collect();
    if !unmatched.is_empty() {
        warnings.push(format!(
            "No priced holding matches the shock for {}; it was not applied.",
            unmatched.join(", ")
        ));
    }

    let nw_immediate_change = round_currency(
        position_impacts
            .iter()
            .map(|p| p.total_change_reporting)
            .sum(),
        &rep_ccy,
    );
    let stressed_nw = round_currency(balance_sheet.net_worth + nw_immediate_change, &rep_ccy);
    // Reserves, card payments and earmarks move with their own currency, as the cash does.
    for row in &mut stressed_bs.liquidity_by_currency {
        let scale = 1.0 + resolve_fx_shock_vs_reporting(&row.currency, &rep_ccy, spec);
        if let Some(rate) = row.fx_to_reporting.as_mut() {
            *rate *= scale;
            row.free_cash_reporting = round_currency(row.free_cash_native * *rate, &rep_ccy);
        }
    }
    let in_reporting = |amount: fn(&CurrencyLiquiditySummary) -> f64| -> f64 {
        stressed_bs
            .liquidity_by_currency
            .iter()
            .filter_map(|row| row.fx_to_reporting.map(|rate| amount(row) * rate))
            .sum()
    };
    let stressed_avail_cash = round_currency(in_reporting(|row| row.free_cash_native), &rep_ccy);
    let stressed_reserves =
        round_currency(in_reporting(|row| row.protected_reserves_native), &rep_ccy);

    stressed_bs.protected_reserves = stressed_reserves;
    stressed_bs.net_worth = stressed_nw;
    stressed_bs.gross_assets = round_currency(balance_sheet.gross_assets + asset_delta, &rep_ccy);
    stressed_bs.liabilities = round_currency(balance_sheet.liabilities + liability_delta, &rep_ccy);
    stressed_bs.cash_on_hand = round_currency(balance_sheet.cash_on_hand + cash_fx_delta, &rep_ccy);
    stressed_bs.marketable_proceeds_before_sale_costs = round_currency(
        balance_sheet.marketable_proceeds_before_sale_costs + mkt_delta,
        &rep_ccy,
    );
    stressed_bs.available_cash_after_commitments_all_ccy_spot = stressed_avail_cash;

    let mut liability_rate_effect = 0.0_f64;
    let mut cumulative_income_payment_effect = 0.0_f64;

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

    let horizon = spec.horizon_months.clamp(1, 120);
    // Falling short without any shock is not something the stress broke.
    let unstressed_deficit = plan.and_then(|p| {
        run_trajectory_kernel(
            balance_sheet,
            goals,
            p,
            &p.assumptions,
            fx_per_usd,
            as_of_date,
            horizon,
            None,
            false,
        )
        .first_deficit_date
    });
    if let Some(date) = unstressed_deficit {
        warnings.push(format!(
            "Even without this stress, the plan falls short of cash on {date}."
        ));
    }
    if !has_monthly_flows(&stressed_plan) {
        warnings.push(
            "No monthly income or spending is set in a plan, so the forward cash test covers only balances, debts, goals and dated payments."
                .to_string(),
        );
    }
    warnings.extend(assumed_loan_terms_note(balance_sheet));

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
        shift_loan_rates(&mut stressed_bs, spec.mortgage_rate_shock_apr);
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

    // Always run: a market fall alone can leave too little to sell.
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
    let first_breach_date = traj.first_deficit_date;
    let first_breach_amt = traj.first_deficit_amount;
    let first_breach_ccy = traj.first_deficit_currency;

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
