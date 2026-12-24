use super::*;
use nami_core::personal_wealth::{
    GoalContributionRule, GoalKind, ImportDataShape, ImportSourceKind, SnapshotItem, SourceLineage,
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

fn sgd_goal(as_of: NaiveDate) -> FinancialGoalRecord {
    let now = Utc::now();
    FinancialGoalRecord {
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
    }
}

#[test]
fn scenario_d_native_currency_goal_funding_and_single_allocation_exact() {
    let hh = fixture_household();
    let fx = fixture_fx_a();
    let (accts, reserves) = fixture_accounts_a();
    let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    let goal1 = sgd_goal(as_of);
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

    let spent = |currency: &str, recorded: Option<f64>| {
        let mut entry = mk_cf("cf_fx", CashflowKind::Expense, 100.0, false);
        entry.currency = currency.into();
        entry.fx_rate_at_tx = recorded;
        let month_end = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let view = EntityViewMode::HouseholdOnly;
        analyze_cashflows("hh_synth", &[entry], &fx, month_end, "JPY", view).months[0]
            .actual_spending
    };
    let market = spent("USD", None);
    assert_eq!(spent("JPY", Some(150.0)), 100.0);
    assert_eq!(spent("USD", Some(market * 0.9 / 100.0)), market * 0.9);
    assert_eq!(spent("USD", Some(1.0 / 150.0)), market);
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

    let free = bs.cash_on_hand - bs.protected_reserves + bs.marketable_proceeds_before_sale_costs;
    let goal = |id: &str, target: f64, currency: &str, months: u32| FinancialGoalRecord {
        goal_id: id.into(),
        name: id.into(),
        target_amount: target,
        currency: currency.into(),
        deadline_date: Some(add_months(as_of, months)),
        ..sgd_goal(as_of)
    };
    let odds = |goals: &[FinancialGoalRecord], months: u32| {
        let config = MonteCarloConfig {
            horizon_months: months,
            num_paths: 100,
            ..Default::default()
        };
        let r = run_long_horizon_monte_carlo(&bs, goals, &plan, None, &config, &fx, as_of, None)
            .unwrap();
        let each: Vec<(String, f64)> = r
            .goal_outcomes
            .iter()
            .map(|g| (g.name.clone(), g.on_time_funding_probability))
            .collect();
        (each, r.joint_goal_success_probability, r.warnings)
    };
    // Two goals that each fit alone cannot both spend the same money.
    let pair = [
        goal("a", free * 0.7, "JPY", 1),
        goal("b", free * 0.7, "JPY", 1),
    ];
    assert_eq!(odds(&pair[..1], 12).1, 1.0);
    let (each, joint, _) = odds(&pair, 12);
    assert_eq!((each[0].1, each[1].1, joint), (1.0, 0.0, 0.0));
    // Due this month: tested in the first step, not assumed funded.
    assert_eq!(odds(&[goal("now", free * 50.0, "JPY", 0)], 12).1, 0.0);
    // Due after the horizon, or without an FX rate: left out and named, never "funded".
    let skipped = [goal("late", 1.0, "JPY", 30), goal("fx", 1.0, "XXX", 3)];
    let (each, _, warnings) = odds(&skipped, 12);
    assert!(each.is_empty());
    assert_eq!(warnings.len(), 3, "{warnings:?}");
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
    let r1 =
        run_long_horizon_monte_carlo(&bs, &[], &plan_vol, None, &cfg, &fx, as_of, None).unwrap();
    let r2 =
        run_long_horizon_monte_carlo(&bs, &[], &plan_vol, None, &cfg, &fx, as_of, None).unwrap();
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
