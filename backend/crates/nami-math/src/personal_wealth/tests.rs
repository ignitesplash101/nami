use super::*;
use nami_core::personal_wealth::{
    GoalContributionRule, ImportDataShape, ImportSourceKind, SourceLineage,
};
use serde_json::{json, Value};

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

// ---------------------------------------------------------------------------
// Regressions
// ---------------------------------------------------------------------------

fn day(text: &str) -> NaiveDate {
    text.parse().unwrap()
}

/// Build a stored record from the fields that matter to a test.
fn record<T: serde::de::DeserializeOwned>(id_field: &str, id: &str, mut fields: Value) -> T {
    let map = fields.as_object_mut().unwrap();
    map.insert(id_field.into(), json!(id));
    for (key, value) in [
        ("owner_id", json!("admin")),
        ("household_id", json!("hh_synth")),
        ("name", json!(id)),
        ("created_at", json!("2026-01-01T00:00:00Z")),
        ("updated_at", json!("2026-01-01T00:00:00Z")),
    ] {
        map.entry(key).or_insert(value);
    }
    serde_json::from_value(fields).unwrap()
}

fn account(id: &str, kind: WealthAccountKind, currency: &str, value: f64) -> WealthAccountRecord {
    mk_acct(
        id,
        id,
        kind,
        currency,
        None,
        QuoteBasis::ValueOnly,
        None,
        Some(value),
        kind.default_liquidity(),
        kind == WealthAccountKind::Equity,
    )
}

fn loan(id: &str, currency: &str, balance: f64, terms: Value) -> WealthAccountRecord {
    WealthAccountRecord {
        mortgage_terms: Some(serde_json::from_value(terms).unwrap()),
        ..account(id, WealthAccountKind::Mortgage, currency, balance)
    }
}

fn snapshot(date: &str, items: Value) -> WealthSnapshotRecord {
    record(
        "snapshot_id",
        date,
        json!({"as_of_date": date, "items": items}),
    )
}

fn goal(id: &str, fields: Value) -> FinancialGoalRecord {
    record("goal_id", id, fields)
}

fn plan(fields: Value) -> WealthPlanRecord {
    let mut plan: WealthPlanRecord = record("plan_id", "plan", fields);
    plan.assumptions = still_world();
    plan
}

/// No returns, inflation, fees or volatility, so every figure can be checked by hand.
fn still_world() -> PlanningAssumptions {
    PlanningAssumptions {
        annual_inflation_rate: 0.0,
        expected_equity_return: 0.0,
        expected_equity_vol: 0.0,
        expected_bond_return: 0.0,
        expected_bond_vol: 0.0,
        expected_cash_return: 0.0,
        annual_fx_vol: 0.0,
        annual_fee_rate: 0.0,
        annual_tax_drag: 0.0,
        ..Default::default()
    }
}

fn sheet_of(
    accounts: &[WealthAccountRecord],
    snapshots: &[WealthSnapshotRecord],
    linked: &[LinkedPortfolioItem],
    currency: &str,
) -> HouseholdBalanceSheet {
    compute_household_balance_sheet(&BalanceSheetInput {
        household: &fixture_household(),
        accounts,
        snapshots,
        linked_positions: linked,
        reserves: &[],
        goals: &[],
        fx_per_usd: &fixture_fx_a(),
        as_of_date: day("2026-12-22"),
        reporting_currency: currency,
        entity_view: EntityViewMode::HouseholdOnly,
        stale_days_threshold: 30,
    })
}

fn projection(
    accounts: &[WealthAccountRecord],
    goals: &[FinancialGoalRecord],
    plan: &WealthPlanRecord,
    currency: &str,
    months: u32,
) -> DeterministicProjectionResult {
    let sheet = sheet_of(accounts, &[], &[], currency);
    run_deterministic_projection(
        &sheet,
        goals,
        plan,
        &fixture_fx_a(),
        day("2026-12-22"),
        months,
    )
}

fn assert_near(actual: f64, expected: f64, tolerance: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: {actual}, expected {expected}"
    );
}

#[test]
fn one_account_seen_through_several_sources_counts_once() {
    let mut linked_account = account("held", WealthAccountKind::Equity, "JPY", 700.0);
    linked_account.source_lineage.linked_portfolio_id = Some("book".into());
    linked_account.source_lineage.linked_position_id = Some("p1".into());
    let position = LinkedPortfolioItem {
        portfolio_id: "book".into(),
        position_id: "p1".into(),
        name: "held".into(),
        ticker: Some("ACME".into()),
        account_kind: WealthAccountKind::Equity,
        entity_scope: EntityScope::Household,
        member_label: None,
        currency: "JPY".into(),
        is_liability: false,
        units: None,
        quote_basis: QuoteBasis::ValueOnly,
        unit_price: None,
        reported_value: Some(720.0),
        liquidity_tier: WealthLiquidityTier::Marketable,
        risk_modeled: true,
        valuation_as_of: Some(day("2026-12-21")),
        source_system: "book".into(),
        lot_key: None,
        tax_wrapper: None,
        locked: false,
        tags: vec![],
    };
    let bank = account("bank", WealthAccountKind::BankCash, "JPY", 1_000.0);
    let mortgage = loan(
        "home",
        "JPY",
        9_000.0,
        json!({"interest_rate_apr": 0.0, "monthly_payment": 100.0}),
    );
    let broker = account(
        "broker",
        WealthAccountKind::BrokerageInvestment,
        "JPY",
        50.0,
    );
    let mut closed = account("closed", WealthAccountKind::BankCash, "JPY", 5_000.0);
    closed.archived = true;
    let statement = snapshot(
        "2026-12-20",
        json!([
            {"item_id": "r1", "account_id": "bank", "name": "Bank", "currency": "JPY", "reported_value": 1_100.0},
            {"item_id": "r2", "account_id": "home", "name": "Home loan", "account_kind": "mortgage", "currency": "JPY", "reported_value": 8_900.0},
            {"item_id": "r3", "account_id": "broker", "name": "Fund A", "account_kind": "brokerage_investment", "currency": "JPY", "reported_value": 30.0},
            {"item_id": "r4", "account_id": "broker", "name": "Fund B", "account_kind": "brokerage_investment", "currency": "JPY", "reported_value": 40.0},
            {"item_id": "r5", "account_id": "closed", "name": "Closed", "currency": "JPY", "reported_value": 5_000.0},
        ]),
    );
    let accounts = [linked_account, bank, mortgage, broker, closed];
    let sheet = sheet_of(&accounts, &[statement], &[position], "JPY");
    assert_eq!(sheet.gross_assets, 720.0 + 1_100.0 + 30.0 + 40.0);
    assert_eq!(sheet.liabilities, 8_900.0);
    // The newer balance keeps the repayment terms of the saved loan.
    assert_eq!(sheet.monthly_debt_service, 100.0);
    assert!(sheet
        .exclusions
        .iter()
        .any(|e| e.item_id == "r5" && e.reason_code == "archived"));

    // A goal that reserves the account reaches both of its holdings.
    let reserved = goal(
        "car",
        json!({"target_amount": 60.0, "currency": "JPY", "reserved_account_ids": ["broker"]}),
    );
    let funded = evaluate_goals(
        &sheet,
        &[reserved],
        &still_world(),
        None,
        &fixture_fx_a(),
        day("2026-12-22"),
    );
    assert_eq!(funded.assessments[0].allocated_today_native, 60.0);
}

#[test]
fn the_waterfall_separates_market_moves_purchases_and_debt() {
    let statement = |date: &str, run: &str, cash: f64, fund: f64, loan: f64, extra: Value| {
        let mut items = vec![
            json!({"item_id": format!("{run}_1"), "account_id": "bank", "name": "Bank", "currency": "JPY", "reported_value": cash}),
            json!({"item_id": format!("{run}_2"), "account_id": "fund", "name": "Fund", "account_kind": "brokerage_investment", "currency": "JPY", "reported_value": fund}),
            json!({"item_id": format!("{run}_3"), "account_id": "loan", "name": "Loan", "account_kind": "mortgage", "currency": "JPY", "reported_value": loan}),
        ];
        items.extend(extra.as_array().unwrap().clone());
        snapshot(date, Value::Array(items))
    };
    let flow = |id: &str, kind: &str, amount: f64| -> CashflowEntryRecord {
        record(
            "entry_id",
            id,
            json!({"date": "2026-12-10", "kind": kind, "amount": amount, "currency": "JPY"}),
        )
    };
    let flows = [
        flow("a", "take_home_income", 300_000.0),
        flow("b", "expense", 320_000.0),
        flow("c", "investment_buy", 250_000.0),
        flow("d", "loan_principal", 20_000.0),
    ];
    let new_fund = json!([{"item_id": "z", "account_id": "fund2", "name": "Fund 2", "account_kind": "brokerage_investment", "currency": "JPY", "reported_value": 50_000.0}]);
    let snapshots = [
        statement(
            "2026-11-30",
            "nov",
            1_000_000.0,
            500_000.0,
            300_000.0,
            json!([]),
        ),
        statement(
            "2026-12-22",
            "dec",
            710_000.0,
            760_000.0,
            280_000.0,
            new_fund,
        ),
    ];
    let history = compute_wealth_history_and_waterfall(
        &fixture_household(),
        &[],
        &snapshots,
        &[],
        &[],
        &[],
        &flows,
        &fixture_fx_a(),
        day("2026-12-22"),
        "JPY",
        EntityViewMode::HouseholdOnly,
    );
    let w = history.latest_waterfall.unwrap();
    assert_eq!(w.total_change, 40_000.0);
    assert_eq!(w.external_flows, -20_000.0);
    assert_eq!(w.market_moves, 60_000.0);
    assert_eq!(w.debt_principal_change, 0.0);
    assert_eq!(w.coverage_change, 0.0);
    assert_eq!(w.unexplained_residual, 0.0);
    assert!(history.warnings.is_empty(), "{:?}", history.warnings);
}

#[test]
fn history_uses_the_rates_saved_with_each_date_and_says_when_there_are_none() {
    let dollars = json!([{"item_id": "a", "account_id": "usd", "name": "USD", "currency": "USD", "reported_value": 100.0}]);
    let mut dated = snapshot("2026-11-30", dollars.clone());
    let run = |opening: &WealthSnapshotRecord| {
        compute_wealth_history_and_waterfall(
            &fixture_household(),
            &[],
            &[opening.clone(), snapshot("2026-12-22", dollars.clone())],
            &[],
            &[],
            &[],
            &[],
            &fixture_fx_a(),
            day("2026-12-22"),
            "JPY",
            EntityViewMode::HouseholdOnly,
        )
    };
    let without_rates = run(&dated);
    assert_eq!(without_rates.points[0].net_worth, 15_000.0);
    assert_eq!(without_rates.warnings.len(), 1);
    assert!(without_rates.warnings[0].contains("2026-11-30"));

    dated.fx_rates_per_usd = IndexMap::from([("JPY".into(), 140.0)]);
    let with_rates = run(&dated);
    assert_eq!(with_rates.points[0].net_worth, 14_000.0);
    assert_eq!(with_rates.latest_waterfall.unwrap().fx_effect, 1_000.0);
    assert!(with_rates.warnings.is_empty());
}

#[test]
fn refunds_and_unfinished_months_do_not_distort_cashflow_averages() {
    let entry = |id: &str, date: &str, kind: &str, amount: f64| -> CashflowEntryRecord {
        record(
            "entry_id",
            id,
            json!({"date": date, "kind": kind, "amount": amount, "currency": "JPY"}),
        )
    };
    let analyse = |entries: &[CashflowEntryRecord]| {
        analyze_cashflows(
            "hh_synth",
            entries,
            &fixture_fx_a(),
            day("2026-12-05"),
            "JPY",
            EntityViewMode::HouseholdOnly,
        )
    };
    // The refund counts whichever order the records are stored in.
    let mut november = vec![
        entry("a", "2026-11-05", "reimbursement", 5_000.0),
        entry("b", "2026-11-10", "expense", 20_000.0),
        entry("c", "2026-11-25", "take_home_income", 100_000.0),
    ];
    assert_eq!(analyse(&november).months[0].actual_spending, 15_000.0);
    november.reverse();
    assert_eq!(analyse(&november).months[0].actual_spending, 15_000.0);

    // Five days of December are not a month without a salary.
    let mut both = november.clone();
    both.push(entry("d", "2026-12-03", "expense", 1_000.0));
    let out = analyse(&both);
    assert_eq!(out.months.len(), 2);
    assert_eq!(out.average_monthly_income, 100_000.0);
    assert_eq!(out.average_actual_spending, 15_000.0);
    assert!(out.warnings.iter().any(|w| w.contains("2026-12")));
    // With nothing else to go on, the unfinished month is still used.
    assert_eq!(analyse(&both[3..]).average_actual_spending, 1_000.0);
}

fn runway(
    accounts: &[WealthAccountRecord],
    entries: &[CashflowEntryRecord],
    bills: &[RecurringCommitmentRecord],
    plan: Option<&WealthPlanRecord>,
) -> LiquidityRunwayResult {
    let as_of = day("2026-12-22");
    let fx = fixture_fx_a();
    let view = EntityViewMode::HouseholdOnly;
    let history = analyze_cashflows("hh_synth", entries, &fx, as_of, "JPY", view);
    let sheet = sheet_of(accounts, &[], &[], "JPY");
    compute_liquidity_runway(&sheet, &history, bills, plan, &fx, as_of, 12)
}

fn total(result: &LiquidityRunwayResult, field: fn(&ForwardCashCalendarEntry) -> f64) -> f64 {
    result.forward_calendar.iter().map(field).sum()
}

#[test]
fn the_runway_charges_every_bill_on_its_own_date() {
    let cash = [account("bank", WealthAccountKind::BankCash, "JPY", 1e9)];
    let bill = |cadence: &str, start: &str, day_of_month: u32, end: Value| {
        record::<RecurringCommitmentRecord>(
            "commitment_id",
            "bill",
            json!({"kind": "expense", "amount": 100.0, "currency": "JPY", "cadence": cadence,
                   "start_date": start, "day_of_month": day_of_month, "end_date": end}),
        )
    };
    for (cadence, start, day_of_month, end, expected) in [
        ("one_off", "2027-01-28", 25, json!(null), 1.0),
        ("one_off", "2026-12-22", 25, json!(null), 0.0),
        ("monthly", "2026-01-28", 28, json!(null), 12.0),
        ("monthly", "2026-01-05", 5, json!("2027-03-04"), 2.0),
        ("quarterly", "2026-11-30", 31, json!(null), 4.0),
        ("annual", "2027-03-31", 25, json!(null), 1.0),
        ("annual", "2025-12-24", 24, json!(null), 1.0),
    ] {
        let bills = [bill(cadence, start, day_of_month, end)];
        let paid = total(&runway(&cash, &[], &bills, None), |e| e.outflow) / 100.0;
        assert_eq!(paid, expected, "{cadence} from {start}");
    }
}

#[test]
fn the_runway_follows_dated_changes_in_the_plan() {
    let cash = [
        account("bank", WealthAccountKind::BankCash, "JPY", 1e9),
        loan(
            "home",
            "JPY",
            12_000.0,
            json!({"interest_rate_apr": 0.0, "monthly_payment": 100.0, "remaining_months": 120}),
        ),
    ];
    // Twelve months of 500 in, 200 out and 100 of loan payments.
    let net = 12.0 * 200.0;
    for (event, expected) in [
        (json!([]), net),
        // In force for the 10 months that end after 10 March.
        (
            json!([{"date": "2027-03-10", "kind": "salary_change", "amount": -100.0}]),
            net - 1_000.0,
        ),
        (
            json!([{"date": "2027-03-10", "kind": "housing_support_loss", "amount": 50.0}]),
            net - 500.0,
        ),
        (
            json!([{"date": "2027-03-10", "kind": "business_income_change", "amount": 70.0}]),
            net + 700.0,
        ),
        (
            json!([{"date": "2027-03-28", "kind": "relocation", "amount": 900.0}]),
            net - 900.0,
        ),
        (
            json!([{"date": "2027-03-28", "kind": "tax_payment", "amount": 900.0}]),
            net - 900.0,
        ),
        (
            json!([{"date": "2027-12-22", "kind": "bonus", "amount": 900.0}]),
            net + 900.0,
        ),
        // Already behind us, so already in the balances.
        (
            json!([{"date": "2026-12-22", "kind": "salary_change", "amount": -100.0}]),
            net,
        ),
        // A new 0% mortgage of 30,000 over 300 months costs 100 a month.
        (
            json!([{"date": "2027-03-10", "kind": "mortgage_drawdown", "amount": 30_000.0, "new_apr": 0.0}]),
            net - 1_000.0,
        ),
    ] {
        let mut events = event.clone();
        for ev in events.as_array_mut().unwrap() {
            ev["event_id"] = json!("e");
            ev["label"] = json!("e");
            ev["currency"] = json!("JPY");
        }
        let p = plan(json!({
            "monthly_income_by_currency": {"JPY": 500.0},
            "monthly_essential_expense_by_currency": {"JPY": 200.0},
            "events": events,
        }));
        let result = runway(&cash, &[], &[], Some(&p));
        let change = total(&result, |e| e.inflow) - total(&result, |e| e.outflow);
        assert_near(change, expected, 0.5, &event.to_string());
    }
}

#[test]
fn loan_payments_are_charged_once_and_missing_ones_are_named() {
    let bank = account("bank", WealthAccountKind::BankCash, "JPY", 10_000.0);
    let terms = json!({"interest_rate_apr": 0.0, "monthly_payment": 100.0});
    let accounts = [bank.clone(), loan("home", "JPY", 50_000.0, terms)];
    let bill = |account_id: Value| -> RecurringCommitmentRecord {
        record(
            "commitment_id",
            "bill",
            json!({"kind": "loan_principal", "amount": 100.0, "currency": "JPY", "essential": false,
                   "start_date": "2026-01-05", "day_of_month": 5, "account_id": account_id}),
        )
    };
    let interest: CashflowEntryRecord = record(
        "entry_id",
        "interest",
        json!({"date": "2026-11-05", "kind": "loan_interest", "amount": 60.0, "currency": "JPY"}),
    );
    let food: CashflowEntryRecord = record(
        "entry_id",
        "food",
        json!({"date": "2026-11-05", "kind": "expense", "amount": 200.0, "currency": "JPY", "essential": true}),
    );
    // The bill is the loan payment, so the loan terms add nothing to it.
    let linked = runway(&accounts, &[], &[bill(json!("home"))], None);
    assert_eq!(linked.monthly_essential_burn, Some(100.0));
    assert_eq!(total(&linked, |e| e.outflow), 1_200.0);
    // An unrelated bill does not replace the loan payment.
    let unrelated = runway(&accounts, &[], &[bill(json!(null))], None);
    assert_eq!(total(&unrelated, |e| e.outflow), 2_400.0);
    // Recorded history already holds the interest part of the payment.
    let history = runway(&accounts, &[interest, food], &[], None);
    assert_eq!(history.monthly_essential_burn, Some(300.0));
    assert_eq!(total(&history, |e| e.outflow), 3_600.0);

    let untold = [
        bank,
        account("home", WealthAccountKind::Mortgage, "JPY", 50_000.0),
    ];
    let silent = runway(&untold, &[], &[], None);
    assert!(silent.warnings.iter().any(|w| w.contains("home")));
    // An empty plan is not a path: it must not promise that no shortfall is coming.
    let empty_plan = plan(json!({}));
    let nothing = runway(&untold[..1], &[], &[], Some(&empty_plan));
    assert_eq!(nothing.projected_path_status, "no_path_configured");
}

#[test]
fn goal_funding_uses_the_right_currency_account_and_target() {
    let accounts = [
        account("cash", WealthAccountKind::BankCash, "USD", 1_000.0),
        account("fund", WealthAccountKind::Equity, "USD", 5_000.0),
    ];
    let sheet = sheet_of(&accounts, &[], &[], "USD");
    let as_of = day("2026-12-22");
    let assess = |goals: &[FinancialGoalRecord], plan: Option<&WealthPlanRecord>| {
        evaluate_goals(&sheet, goals, &still_world(), plan, &fixture_fx_a(), as_of)
    };
    let fields = |extra: Value| {
        let mut fields =
            json!({"target_amount": 10_000.0, "currency": "USD", "deadline_date": "2027-12-22"});
        for (key, value) in extra.as_object().unwrap() {
            fields[key] = value.clone();
        }
        fields
    };

    // 15,000 JPY a month is 100 USD, not 15,000 USD.
    let rule = |allow: bool| json!({"contribution_rule": {"monthly_amount": 15_000.0, "source_currency": "JPY", "allow_fx_conversion": allow}});
    let converted = &assess(&[goal("g", fields(rule(true)))], None).assessments[0];
    assert_eq!(converted.planned_monthly_contribution_native, 100.0);
    assert_eq!(converted.projected_at_deadline_native, 1_000.0 + 1_200.0);
    let refused = &assess(&[goal("g", fields(rule(false)))], None).assessments[0];
    assert_eq!(refused.planned_monthly_contribution_native, 0.0);
    assert!(refused
        .funding_constraints
        .iter()
        .any(|c| c.contains("monthly contribution in JPY is not counted")));
    // A plan states its override in the goal's currency.
    let with_override = plan(json!({"goal_contribution_overrides": {"g": 70.0}}));
    let overridden =
        &assess(&[goal("g", fields(rule(false)))], Some(&with_override)).assessments[0];
    assert_eq!(overridden.planned_monthly_contribution_native, 70.0);

    // Selling the reserved fund leaves the cash for the other goal, and covers inflation too.
    let from_fund = goal(
        "fund_goal",
        fields(
            json!({"target_amount": 4_000.0, "priority": 1, "reserved_account_ids": ["fund"],
                      "inflation_indexed": true, "inflation_rate_override": 0.10}),
        ),
    );
    let from_cash = goal(
        "cash_goal",
        fields(json!({"target_amount": 1_000.0, "priority": 2})),
    );
    let both = assess(&[from_fund, from_cash], None);
    assert_eq!(both.assessments[0].allocated_today_native, 4_400.0);
    assert_eq!(both.assessments[0].status, "funded");
    assert_eq!(both.assessments[1].allocated_today_native, 1_000.0);
}

#[test]
fn a_goal_uses_only_the_accounts_and_currencies_it_allows() {
    let accounts = [
        account("cash", WealthAccountKind::BankCash, "USD", 1_000.0),
        account("trip", WealthAccountKind::BankCash, "USD", 300.0),
        account("fund", WealthAccountKind::Equity, "USD", 5_000.0),
        account("yen", WealthAccountKind::BankCash, "JPY", 150_000.0),
    ];
    let sheet = sheet_of(&accounts, &[], &[], "USD");
    let as_of = day("2026-12-22");
    let assess = |extra: Value| {
        let mut fields =
            json!({"target_amount": 2_000.0, "currency": "USD", "deadline_date": "2027-12-22"});
        for (key, value) in extra.as_object().unwrap() {
            fields[key] = value.clone();
        }
        let goals = [goal("g", fields)];
        evaluate_goals(&sheet, &goals, &still_world(), None, &fixture_fx_a(), as_of)
    };
    let funded = |extra: Value| assess(extra).assessments[0].allocated_today_native;
    let anywhere = json!({"allow_fx_conversion": true});

    let open = assess(json!({}));
    assert_eq!(open.assessments[0].allocated_today_native, 1_300.0);
    let left_out = open.warnings.iter().find(|w| w.contains("5000.00 USD"));
    assert!(left_out.is_some(), "{:?}", open.warnings);

    assert_eq!(funded(json!({"eligible_account_ids": ["trip"]})), 300.0);
    let with_fund = assess(json!({"eligible_account_ids": ["trip", "fund"]}));
    assert_eq!(with_fund.assessments[0].allocated_today_native, 2_000.0);
    assert!(with_fund.warnings.is_empty(), "{:?}", with_fund.warnings);

    // Yen pays for a dollar goal only when conversion is allowed.
    let yen = |rule: &Value, restrictions: Value| {
        json!({"eligible_account_ids": ["yen"], "contribution_rule": rule,
               "funding_restrictions": restrictions})
    };
    assert_eq!(funded(yen(&json!({}), json!([]))), 0.0);
    let converted = funded(yen(&anywhere, json!([])));
    assert!(converted > 900.0 && converted <= 1_000.0, "{converted}");
    assert_eq!(funded(yen(&anywhere, json!(["no_fx_conversion"]))), 0.0);

    let unusable = assess(json!({"reserved_account_ids": ["yen"]}));
    assert_eq!(unusable.assessments[0].allocated_today_native, 0.0);
    assert!(
        unusable.conflicts[0].contains("'yen'"),
        "{:?}",
        unusable.conflicts
    );
}

#[test]
fn each_loan_is_repaid_on_its_own_terms() {
    let cash = account("bank", WealthAccountKind::BankCash, "USD", 1e9);
    let idle = plan(json!({}));
    let terms = |extra: Value| {
        let mut terms = json!({"interest_rate_apr": 0.065, "monthly_payment": 3_160.34, "remaining_months": 360});
        for (key, value) in extra.as_object().unwrap() {
            terms[key] = value.clone();
        }
        terms
    };
    let home = loan("home", "USD", 500_000.0, terms(json!({})));
    let paid_down = projection(&[cash.clone(), home.clone()], &[], &idle, "USD", 120);
    let last = paid_down.points.last().unwrap();
    assert_near(last.liabilities_nominal, 423_880.65, 1.0, "after ten years");

    // A second loan keeps its own rate and payment.
    let car = loan(
        "car",
        "USD",
        12_000.0,
        json!({"interest_rate_apr": 0.0, "monthly_payment": 1_000.0}),
    );
    let both = projection(&[cash.clone(), home.clone(), car], &[], &idle, "USD", 120);
    assert_near(
        both.points[11].debt_service_reporting,
        4_160.34,
        0.01,
        "both loans",
    );
    assert_near(
        both.points[12].debt_service_reporting,
        3_160.34,
        0.01,
        "car repaid",
    );
    assert_near(
        both.points[119].liabilities_nominal,
        last.liabilities_nominal,
        0.01,
        "home loan unaffected",
    );

    // Six payments at 6.5%, then 7% over the 354 months left, from an event or from the loan.
    let reset = plan(json!({"events": [
        {"event_id": "r", "date": "2027-07-22", "kind": "rate_reset", "label": "r", "amount": 0.0, "new_apr": 0.07}
    ]}));
    let agreed = loan(
        "home",
        "USD",
        500_000.0,
        terms(json!({"rate_reset_date": "2027-07-22", "rate_reset_apr": 0.07})),
    );
    for (account, plan) in [(&home, &reset), (&agreed, &idle)] {
        let run = projection(&[cash.clone(), account.clone()], &[], plan, "USD", 12);
        assert_near(
            run.points[5].debt_service_reporting,
            3_160.34,
            0.01,
            "before",
        );
        assert_near(run.points[6].debt_service_reporting, 3_324.82, 0.5, "after");
    }

    // Without terms the assumed rate is disclosed.
    let bare = account("home", WealthAccountKind::Mortgage, "USD", 500_000.0);
    let assumed = projection(&[cash, bare], &[], &idle, "USD", 12);
    assert!(assumed
        .warnings
        .iter()
        .any(|w| w.contains("home") && w.contains("2.5%")));
    assert!(!paid_down.warnings.iter().any(|w| w.contains("2.5%")));
}

#[test]
fn plan_events_and_goals_take_each_amount_once() {
    let cash = [account("bank", WealthAccountKind::BankCash, "JPY", 1_000.0)];
    let event = |date: &str, kind: &str, amount: f64| {
        json!({"event_id": "e", "date": date, "kind": kind, "label": "e", "amount": amount,
               "currency": "JPY", "target_goal_id": "home"})
    };
    let end = |goals: &[FinancialGoalRecord], events: Vec<Value>| {
        projection(&cash, goals, &plan(json!({ "events": events })), "JPY", 24)
    };

    // A bonus already received is in the balance; the note says it is left out.
    let past = end(&[], vec![event("2026-06-01", "bonus", 500.0)]);
    assert_eq!(past.terminal_net_worth_nominal, 1_000.0);
    assert!(past.warnings.iter().any(|w| w.contains("2026-06-01")));
    // An event counts from its own month, not from the step before it.
    let bonus = end(&[], vec![event("2027-03-10", "bonus", 500.0)]);
    assert_eq!(bonus.points[1].income_reporting, 0.0);
    assert_eq!(bonus.points[2].income_reporting, 500.0);

    // Instalments are part of the target, not on top of it.
    let home = goal(
        "home",
        json!({"target_amount": 800.0, "currency": "JPY", "deadline_date": "2027-12-22"}),
    );
    let installments = vec![
        event("2027-03-10", "goal_installment", 300.0),
        event("2027-06-10", "goal_installment", 200.0),
    ];
    let bought = end(&[home], installments);
    assert_eq!(bought.terminal_net_worth_nominal, 200.0);
    let paid: Vec<f64> = bought
        .points
        .iter()
        .map(|p| p.goal_payments_reporting)
        .filter(|p| *p > 0.0)
        .collect();
    assert_eq!(paid, [300.0, 200.0, 300.0]);

    // An emergency reserve is kept, not spent, and a later goal cannot use it.
    let reserve = goal(
        "reserve",
        json!({"goal_kind": "emergency_reserve", "target_amount": 700.0, "currency": "JPY"}),
    );
    assert_eq!(
        end(std::slice::from_ref(&reserve), vec![]).terminal_net_worth_nominal,
        1_000.0
    );
    let early = FinancialGoalRecord {
        deadline_date: Some(day("2027-03-22")),
        ..reserve
    };
    let trip = goal(
        "trip",
        json!({"target_amount": 400.0, "currency": "JPY", "deadline_date": "2027-06-22", "priority": 2}),
    );
    assert_eq!(
        end(&[early, trip], vec![]).terminal_net_worth_nominal,
        700.0
    );

    // A drawn mortgage buys a home, so net worth does not fall by the loan.
    let drawn = end(
        &[],
        vec![event("2027-03-10", "mortgage_drawdown", 30_000.0)],
    );
    assert_near(
        drawn.points[2].net_worth_nominal,
        1_000.0,
        100.0,
        "after drawdown",
    );
    assert_near(drawn.points[2].liabilities_nominal, 30_000.0, 100.0, "debt");
}

#[test]
fn simulated_shortfalls_and_comparisons_use_matching_units_and_assumptions() {
    let accounts = [account(
        "bank",
        WealthAccountKind::BankCash,
        "JPY",
        150_000.0,
    )];
    let sheet = sheet_of(&accounts, &[], &[], "JPY");
    let dollars = goal(
        "trip",
        json!({"target_amount": 3_000.0, "currency": "USD", "deadline_date": "2027-06-22"}),
    );
    let base = plan(json!({}));
    let mut optimist = base.clone();
    optimist.assumptions.expected_cash_return = 0.10;
    let run = |config: &MonteCarloConfig| {
        run_long_horizon_monte_carlo(
            &sheet,
            std::slice::from_ref(&dollars),
            &base,
            Some(&optimist),
            config,
            &fixture_fx_a(),
            day("2026-12-22"),
            None,
        )
        .unwrap()
    };
    let config = MonteCarloConfig {
        horizon_months: 12,
        num_paths: 10,
        ..Default::default()
    };
    // 150,000 JPY pays for 1,000 of the 3,000 USD.
    let plain = run(&config);
    assert_eq!(plain.goal_outcomes[0].currency, "USD");
    assert_eq!(
        plain.goal_outcomes[0].mean_shortfall_when_underfunded,
        2_000.0
    );
    assert_eq!(
        plain.goal_outcomes[0].p90_shortfall_when_underfunded,
        2_000.0
    );

    // The plans differ only in their assumptions, so one shared override makes them equal.
    let shared = PlanningAssumptions {
        expected_cash_return: 0.03,
        ..still_world()
    };
    let overridden = run(&MonteCarloConfig {
        assumptions_override: Some(shared),
        ..config
    });
    assert_eq!(overridden.comparison_delta_terminal_p50, Some(0.0));
    assert!(overridden.max_deterministic_deviation.unwrap() <= 1e-6);
}

#[test]
fn stress_tests_liquidity_matches_tickers_and_moves_reserves_with_their_currency() {
    let as_of = day("2026-12-22");
    let fx = fixture_fx_a();
    let stress = |sheet: &HouseholdBalanceSheet, plan: Option<&WealthPlanRecord>, spec: Value| {
        let spec: HouseholdStressSpec = serde_json::from_value(spec).unwrap();
        run_household_stress(sheet, &[], plan, &spec, &fx, as_of)
    };
    let accounts = [
        account("bank", WealthAccountKind::BankCash, "JPY", 100.0),
        account("fund", WealthAccountKind::Equity, "JPY", 1_000.0),
    ];
    let sheet = sheet_of(&accounts, &[], &[], "JPY");
    let spender = plan(json!({"monthly_essential_expense_by_currency": {"JPY": 80.0}}));
    // 1,100 lasts a year of spending; after a 50% fall 600 does not.
    let calm = stress(&sheet, Some(&spender), json!({"horizon_months": 12}));
    assert_eq!(calm.first_liquidity_breach_date, None);
    let fall = stress(
        &sheet,
        Some(&spender),
        json!({"horizon_months": 12, "equity_price_shock_pct": -0.5}),
    );
    assert_eq!(fall.first_liquidity_breach_date, Some(day("2027-08-22")));
    let longer = stress(&sheet, Some(&spender), json!({"horizon_months": 24}));
    assert!(longer.warnings.iter().any(|w| w.contains("Even without")));

    // The fixture's equity has the ticker ACME.
    let named = stress(
        &sheet,
        None,
        json!({"ticker_shocks_pct": {"acme": -0.10, "OTHER": -0.90}}),
    );
    assert_eq!(named.net_worth_change, -100.0);
    let missed: Vec<_> = named
        .warnings
        .iter()
        .filter(|w| w.contains("OTHER"))
        .collect();
    assert_eq!(missed.len(), 1);
    assert!(!missed[0].contains("acme"));

    // USD 1,000 with USD 400 reserved leaves USD 600, which is what the shock moves.
    let reserve: ReservePolicyRecord = record(
        "reserve_id",
        "r",
        json!({"currency": "USD", "target_amount": 400.0}),
    );
    let dollars = compute_household_balance_sheet(&BalanceSheetInput {
        household: &fixture_household(),
        accounts: &[account("usd", WealthAccountKind::BankCash, "USD", 1_000.0)],
        snapshots: &[],
        linked_positions: &[],
        reserves: &[reserve],
        goals: &[],
        fx_per_usd: &fx,
        as_of_date: as_of,
        reporting_currency: "JPY",
        entity_view: EntityViewMode::HouseholdOnly,
        stale_days_threshold: 30,
    });
    let weaker = stress(
        &dollars,
        None,
        json!({"fx_shocks_vs_reporting_pct": {"USD": -0.10}}),
    );
    assert_eq!(weaker.baseline_available_cash, 90_000.0);
    assert_eq!(weaker.stressed_available_cash, 81_000.0);
}

#[test]
fn a_rate_shock_raises_each_loan_from_its_own_rate() {
    let accounts = [
        account("bank", WealthAccountKind::BankCash, "USD", 38_000.0),
        loan(
            "home",
            "USD",
            500_000.0,
            json!({"interest_rate_apr": 0.065, "monthly_payment": 3_160.34, "remaining_months": 360}),
        ),
    ];
    let sheet = sheet_of(&accounts, &[], &[], "USD");
    let breach = |shock: f64| {
        let spec = HouseholdStressSpec {
            mortgage_rate_shock_apr: shock,
            horizon_months: 12,
            ..Default::default()
        };
        let idle = plan(json!({}));
        run_household_stress(
            &sheet,
            &[],
            Some(&idle),
            &spec,
            &fixture_fx_a(),
            day("2026-12-22"),
        )
        .first_liquidity_breach_date
    };
    // A year costs 37,924 at 6.5% and 39,918 at 7%, so only the shock runs out of cash.
    assert_eq!(breach(0.0), None);
    assert_eq!(breach(0.005), Some(day("2027-12-22")));
}
