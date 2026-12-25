use super::*;

// ============================================================================
// 5. Shared Monthly Trajectory Engine: Deterministic + Seeded Long-Horizon MC
// ============================================================================

#[derive(Debug, Clone)]
pub(super) struct TrajectoryOutput {
    pub(super) points: Vec<MonthlyProjectionPoint>,
    pub(super) first_deficit_month: Option<u32>,
    pub(super) first_deficit_date: Option<NaiveDate>,
    pub(super) first_deficit_amount: Option<f64>,
    pub(super) first_deficit_currency: Option<String>,
    /// Unpaid part of each goal, in the goal's own currency.
    pub(super) goal_shortfalls: Vec<f64>,
    pub(super) goal_funded_on_time: Vec<bool>,
}

/// Goals a run of this length can test, plus a note for each goal or event it leaves out.
/// An untested goal must never be reported as funded.
fn testable_goals(
    goals: &[FinancialGoalRecord],
    events: &[TimelineEvent],
    rep_ccy: &str,
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    horizon_months: u32,
) -> (Vec<FinancialGoalRecord>, Vec<String>) {
    let mut notes = Vec::new();
    let mut tested = Vec::new();
    for goal in goals.iter().filter(|g| !g.archived) {
        if goal
            .deadline_date
            .is_some_and(|d| months_between(as_of_date, d) > horizon_months)
        {
            notes.push(format!(
                "Goal '{}' was not tested: it is due after this {horizon_months}-month projection ends. Use a longer horizon.",
                goal.name
            ));
        } else if fx_rate_between(&goal.currency, rep_ccy, fx_per_usd).is_none() {
            notes.push(format!(
                "Goal '{}' was not tested: no FX rate {} -> {rep_ccy} is available.",
                goal.name, goal.currency
            ));
        } else {
            tested.push(goal.clone());
        }
    }
    tested.sort_by_key(|g| g.priority);
    for event in events {
        if event.date <= as_of_date {
            notes.push(format!(
                "The {} event is left out: it is not after {as_of_date}, so today's balances are taken to include it.",
                event.date
            ));
        } else if fx_rate_between(&event.currency, rep_ccy, fx_per_usd).is_none() {
            notes.push(format!(
                "The {} event is left out: no FX rate {} -> {rep_ccy} is available.",
                event.date, event.currency
            ));
        }
    }
    (tested, notes)
}

/// Shared monthly simulation kernel executed by BOTH deterministic planning and every
/// Monte Carlo path. With `zero_vol == true`, shocks are identically zero so every MC path
/// reproduces the deterministic trajectory identically.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_trajectory_kernel(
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
    let mut illiquid_assets = balance_sheet.illiquid_assets;
    let mut loans = LoanBook::open(balance_sheet, fx_per_usd, |_| true);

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
                .map(|d| months_between(as_of_date, d).max(1))
                .unwrap_or(h)
        })
        .collect();
    let mut goal_shortfalls = vec![0.0_f64; active_goals.len()];
    let mut goal_funded_on_time = vec![false; active_goals.len()];

    // Pre-index timeline events by month index 1..=h
    let mut events_by_month: HashMap<u32, Vec<&TimelineEvent>> = HashMap::new();
    // Part of each goal that dated instalments pay, so the final payment covers only the rest
    let mut paid_by_installments = vec![0.0_f64; active_goals.len()];
    let goal_paid_by = |ev: &TimelineEvent| {
        (ev.kind == TimelineEventKind::GoalInstallment)
            .then(|| {
                active_goals
                    .iter()
                    .position(|g| ev.target_goal_id.as_deref() == Some(g.goal_id.as_str()))
            })
            .flatten()
    };
    for ev in &plan.events {
        let Some(m) = monthly_step_for(as_of_date, ev.date).filter(|m| *m <= h) else {
            continue;
        };
        events_by_month.entry(m).or_default().push(ev);
        if let Some(idx) = goal_paid_by(ev) {
            if let Some(rate) =
                fx_rate_between(&ev.currency, &active_goals[idx].currency, fx_per_usd)
            {
                paid_by_installments[idx] += ev.amount.abs() * rate;
            }
        }
    }
    // Money a reached reserve goal keeps aside; later goals cannot spend it
    let mut held_for_reserve_goals = 0.0_f64;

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
        let mut installments: Vec<(usize, f64)> = Vec::new();
        if let Some(evs) = events_by_month.get(&m) {
            for ev in evs {
                let Some(base_fx) = fx_rate_between(&ev.currency, rep_ccy, fx_per_usd) else {
                    continue;
                };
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
                    TimelineEventKind::GoalInstallment => match goal_paid_by(ev) {
                        Some(idx) => installments.push((idx, amt_rep.abs())),
                        None => one_off_outflow += amt_rep.abs(),
                    },
                    TimelineEventKind::MortgageDrawdown => {
                        // The drawn money buys the property, so assets rise with the debt
                        illiquid_assets += amt_rep.abs();
                        loans.draw_mortgage(amt_rep.abs(), ev.new_apr);
                    }
                    TimelineEventKind::RateReset => {
                        if let Some(new_apr) = ev.new_apr {
                            loans.reset_rate(ev.target_account_id.as_deref(), new_apr);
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

        let actual_debt_service = loans.pay_month(step_date);

        // Step 3: Goal payments due in month m
        let mut goal_payments = 0.0_f64;
        let mut spendable = (liquid_cash + inflow_total
            - expenses_total
            - actual_debt_service
            - protected_reserve_floor
            - held_for_reserve_goals
            + investable_eq
            + investable_bond)
            .max(0.0);
        for (idx, amount_rep) in installments {
            goal_payments += amount_rep;
            let unpaid_rep = (amount_rep - spendable).max(0.0);
            spendable = (spendable - amount_rep).max(0.0);
            if let Some(goal_fx) = fx_rate_between(&active_goals[idx].currency, rep_ccy, fx_per_usd)
            {
                goal_shortfalls[idx] += unpaid_rep / goal_fx;
            }
            goal_funded_on_time[idx] &= unpaid_rep <= 1e-6;
        }
        for (idx, g) in active_goals.iter().enumerate() {
            if goal_deadlines[idx] == m {
                let Some(base_fx) = fx_rate_between(&g.currency, rep_ccy, fx_per_usd) else {
                    continue;
                };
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
                let needed_rep = (target_native - paid_by_installments[idx]).max(0.0) * eff_fx;
                let paid = needed_rep.min(spendable);
                spendable -= paid;
                if g.goal_kind == GoalKind::EmergencyReserve {
                    held_for_reserve_goals += paid;
                } else {
                    goal_payments += paid;
                }
                goal_shortfalls[idx] += (needed_rep - paid) / eff_fx;
                goal_funded_on_time[idx] = goal_shortfalls[idx] <= 1e-6;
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
        let liabilities = loans.balance();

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
    let (tested_goals, mut notes) =
        testable_goals(goals, &plan.events, &rep_ccy, fx_per_usd, as_of_date, h);
    let mut main = run_trajectory_kernel(
        balance_sheet,
        &tested_goals,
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
        &tested_goals,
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

    notes.extend(assumed_loan_terms_note(balance_sheet));
    if !has_monthly_flows(plan) {
        notes.push(
            "This plan states no monthly income or spending, so the projection covers only balances, debts, goals and dated events."
                .to_string(),
        );
    }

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
        warnings: {
            notes.extend(goal_summary.warnings);
            notes
        },
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

/// Derive a deterministic 32-byte seed for path `path_index` so replays and matched
/// plan comparisons share identical random shock draws regardless of batch size.
pub(super) fn derive_path_seed(base_seed: u64, path_index: usize) -> [u8; 32] {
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

/// Build lower-triangular Cholesky factor for `(equity, bond, fx)` correlations (PSD-clamped).
pub(super) fn cholesky_3x3(eq_fx_corr: f64) -> Matrix3<f64> {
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

pub(super) fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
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

    // Overridden assumptions apply to both plans, so a comparison differs only by the plans.
    let comparison = comparison_plan.map(|cplan| {
        let assumptions = config.assumptions_override.as_ref();
        (cplan, assumptions.unwrap_or(&cplan.assumptions))
    });

    let zero_vol = assump.expected_equity_vol <= 0.0
        && assump.expected_bond_vol <= 0.0
        && assump.annual_fx_vol <= 0.0;

    let det_ref = if zero_vol {
        let plan_as_run = WealthPlanRecord {
            assumptions: assump.clone(),
            ..plan.clone()
        };
        Some(run_deterministic_projection(
            balance_sheet,
            goals,
            &plan_as_run,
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

    let (active_goals, mut warnings) =
        testable_goals(goals, &plan.events, &rep_ccy, fx_per_usd, as_of_date, h);
    if active_goals.is_empty() {
        warnings.push(
            "No goal was tested, so the joint goal success probability carries no information."
                .to_string(),
        );
    }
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
                &active_goals,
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
            if let Some((cplan, cplan_assump)) = comparison {
                let comp_out = run_trajectory_kernel(
                    balance_sheet,
                    &active_goals,
                    cplan,
                    cplan_assump,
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
            mean_shortfall_when_underfunded: round_currency(mean_sf, &g.currency),
            p90_shortfall_when_underfunded: round_currency(p90_sf, &g.currency),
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
    missing_coverage_notes.extend(assumed_loan_terms_note(balance_sheet));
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
        warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    })
}
