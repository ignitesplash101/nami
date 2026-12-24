//! Phase 80 Baseline Regression Suite (2 passing controls + 9 pre-fix failures).
//!
//! Included from `phase79_exact_preview_and_quantity_sizing.rs` so it shares the frozen
//! synthetic six-run helpers (`make_six_runs`, `make_six_runs_with_opening_cash`,
//! `make_share_position`, `attach_positions`, `rule_floor`, `rule_cap`).

use super::*;

fn standard_accts(fee_a: Option<f64>, fee_b: Option<f64>) -> Vec<SizingAccountConfig> {
    vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 200.0,
            locked_shares: 180.0,
            step_shares: Some(10.0),
            fee_fixed_reporting: fee_a,
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 100.0,
            locked_shares: 90.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: fee_b,
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ]
}

fn build_fixture(
    analysis_id: &str,
    rules: &[ComparisonThresholdRule],
) -> (
    Vec<AnalysisRunRecord>,
    nami_core::analysis::ComparisonMatrixView,
) {
    let runs = make_six_runs(analysis_id).to_vec();
    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");
    (runs, mat)
}

/// Control 1: A (200/180, step 10, S$1) + B (100/90, step 1, S$2) -> sole 29 sh (20+9),
/// gross S$2,900, fees S$3, net cash +S$2,897, post-fee NAV S$99,997,
/// net effects +S$671.00, +S$656.85, -S$341.59. Explicit B fee = Some(0.0) -> total fee S$1.
#[test]
fn control_01_standard_after_fee_and_explicit_zero_fee() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_c1", &rules);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: standard_accts(Some(1.0), Some(2.0)),
            ..Default::default()
        },
        Some("ancmp_p80_c1"),
        "SGD",
        "en",
    );
    assert_eq!(ps.status, "feasible");
    assert_eq!(ps.proof_status, "verified_pass");
    assert_eq!(ps.feasible_sizes, vec![29.0]);
    let rec = ps.recommended_point.as_ref().expect("recommended");
    assert!((rec.account_legs[0].delta_shares + 20.0).abs() < 1e-9);
    assert!((rec.account_legs[1].delta_shares + 9.0).abs() < 1e-9);
    let fs = rec.fee_summary.as_ref().expect("fee summary");
    assert!((fs.gross_transfer_reporting - 2900.0).abs() < 1e-9);
    assert!((fs.total_fee_reporting - 3.0).abs() < 1e-9);
    assert!((fs.net_cash_delta_reporting - 2897.0).abs() < 1e-9);
    assert!((fs.post_fee_nav_reporting - 99997.0).abs() < 1e-9);
    assert!(fs.fee_schedule_complete);
    assert_eq!(rec.per_market_effects[0].delta_display, "+S$671.00");
    assert_eq!(rec.per_market_effects[1].delta_display, "+S$656.85");
    assert_eq!(rec.per_market_effects[2].delta_display, "-S$341.59");

    // Explicit zero fee on B (Some(0.0)) is known and gives total fee S$1.
    let ps_zero_b = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: standard_accts(Some(1.0), Some(0.0)),
            ..Default::default()
        },
        Some("ancmp_p80_c1z"),
        "SGD",
        "en",
    );
    assert_eq!(ps_zero_b.status, "feasible");
    assert_eq!(ps_zero_b.proof_status, "verified_pass");
    let fs_z = ps_zero_b
        .recommended_point
        .as_ref()
        .unwrap()
        .fee_summary
        .as_ref()
        .unwrap();
    assert!(fs_z.fee_schedule_complete);
    assert!((fs_z.total_fee_reporting - 1.0).abs() < 1e-9);
}

/// Control 2: Fees of S$4 and S$6 leave no solution (edited sell-off protects only S$649.847016).
#[test]
fn control_02_higher_fees_4_and_6_infeasible() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_c2", &rules);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            preview_size: Some(29.0),
            account_constraints: standard_accts(Some(4.0), Some(6.0)),
            ..Default::default()
        },
        Some("ancmp_p80_c2"),
        "SGD",
        "en",
    );
    assert_eq!(ps.status, "infeasible");
    assert_eq!(ps.proof_status, "proved_infeasible");
    assert!(ps.feasible_sizes.is_empty());
    assert!(ps.multi_market_test_offer.is_none());
    let pv29 = ps.selected_preview.as_ref().expect("preview 29");
    assert!(!pv29.feasible);
    assert!((pv29.per_market_effects[1].delta_reporting.unwrap() - 649.8470160659843).abs() < 1e-6);
}

/// Failure 1: Omitting only B's fee (include_fees=true, gross_only_if_fees_missing=false)
/// MUST NOT return verified_pass, MUST NOT mark fee_schedule_complete, and MUST NOT confirm.
#[test]
fn fail_01_omit_only_b_fee_must_not_pass_or_confirm() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_f1", &rules);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            gross_only_if_fees_missing: false,
            account_constraints: standard_accts(Some(1.0), None),
            ..Default::default()
        },
        Some("ancmp_p80_f1"),
        "SGD",
        "en",
    );
    assert_ne!(
        ps.proof_status, "verified_pass",
        "missing B fee must not return verified_pass (got status={} proof_status={})",
        ps.status, ps.proof_status
    );
    assert!(!ps.confirmable, "missing B fee must not be confirmable");
    assert!(
        ps.multi_market_test_offer
            .as_ref()
            .map(|o| !o.confirmable)
            .unwrap_or(true),
        "missing B fee must not emit a confirmable offer"
    );
    if let Some(fs) = ps
        .recommended_point
        .as_ref()
        .and_then(|p| p.fee_summary.as_ref())
    {
        assert!(
            !fs.fee_schedule_complete,
            "partial fee schedule must never claim fee_schedule_complete=true"
        );
    }
}

/// Failure 2: Omitting both fees (include_fees=true, gross_only_if_fees_missing=false)
/// MUST fail closed (incomplete / missing_data) with no confirmable offer.
#[test]
fn fail_02_omit_both_fees_must_not_pass_or_confirm() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_f2", &rules);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            gross_only_if_fees_missing: false,
            account_constraints: standard_accts(None, None),
            ..Default::default()
        },
        Some("ancmp_p80_f2"),
        "SGD",
        "en",
    );
    assert_eq!(ps.status, "incomplete");
    assert_eq!(ps.proof_status, "missing_data");
    assert!(!ps.confirmable);
    assert!(ps.multi_market_test_offer.is_none());
}

/// Failure 3: Omitting both fees WITH gross_only_if_fees_missing=true returns an explicitly
/// labeled gross-only estimate with NO verified_pass and NO after-fee confirmation.
#[test]
fn fail_03_omit_both_fees_with_gross_only_opt_in_is_unconfirmable_estimate() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_f3", &rules);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            gross_only_if_fees_missing: true,
            account_constraints: standard_accts(None, None),
            ..Default::default()
        },
        Some("ancmp_p80_f3"),
        "SGD",
        "en",
    );
    assert_ne!(
        ps.proof_status, "verified_pass",
        "gross-only estimate must not claim verified_pass"
    );
    assert!(
        !ps.confirmable,
        "gross-only estimate must not allow after-fee confirmation"
    );
    assert!(
        ps.multi_market_test_offer
            .as_ref()
            .map(|o| !o.confirmable)
            .unwrap_or(true),
        "gross-only opt-in must not return a confirmable after-fee offer"
    );
    let rec = ps
        .recommended_point
        .as_ref()
        .expect("gross-only estimate should still surface the gross candidate");
    let fs = rec.fee_summary.as_ref().expect("fee summary");
    assert!(fs.gross_only_preview);
    assert!(!fs.fee_schedule_complete);
    assert!(!rec.confirmable);
}

/// Failure 4: Changing only B's unit mark to S$110 causes leg gross S$2,990 != S$2,900 offer.
/// Must block the inconsistent preview and explicitly identify the mark mismatch.
#[test]
fn fail_04_mismatched_marks_b_110_blocked() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let (runs, mat) = build_fixture("an_p80_f4", &rules);

    let mut accts = standard_accts(Some(1.0), Some(2.0));
    accts[1].unit_price_reporting = Some(110.0);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: accts,
            ..Default::default()
        },
        Some("ancmp_p80_f4"),
        "SGD",
        "en",
    );
    assert_ne!(ps.status, "feasible", "mismatched marks must be blocked");
    assert!(!ps.confirmable);
    assert!(ps.multi_market_test_offer.is_none());
    let joined = format!(
        "{} {} {}",
        ps.headline,
        ps.summary_markdown,
        ps.warnings.join(" ")
    )
    .to_lowercase();
    assert!(
        joined.contains("mismatch") || joined.contains("inconsistent") || joined.contains("mark"),
        "must identify mark mismatch, got: {joined}"
    );
}

/// Failure 5: Saved portfolio created via normal valuation path (`payload["valuation_positions"]`,
/// no `manual_price`, no `pinned_marks`) must resolve dated position marks by identity and succeed.
#[test]
fn fail_05_normal_valuation_positions_without_manual_price() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let mut runs = make_six_runs("an_p80_f5").to_vec();
    let positions = vec![
        make_share_position(
            "pos_pltr_a",
            "PLTR",
            200.0,
            None, // NO manual_price — normal MTM valuation!
            "Account A",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=180 step_shares=10 fee_fixed=1",
        ),
        make_share_position(
            "pos_pltr_b",
            "PLTR",
            100.0,
            None, // NO manual_price — normal MTM valuation!
            "Account B",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=90 step_shares=1 fee_fixed=2",
        ),
    ];
    attach_positions(&mut runs, positions);
    // Store normal `create_analysis_run` `valuation_positions` payload (USD mark 77.06535 * fx 1.29760003 = S$100.00).
    let fx_usd_to_sgd = 1.29760003_f64;
    let usd_price = 100.0 / fx_usd_to_sgd;
    let val_positions = json!([
        {
            "position_id": "pos_pltr_a",
            "instrument_id": "inst_PLTR_Account A",
            "ticker": "PLTR",
            "quantity": 200.0,
            "unit_multiplier": 1.0,
            "original_currency": "USD",
            "current_price_local": usd_price,
            "fx_rate_to_reporting": fx_usd_to_sgd,
            "reporting_market_value": 20000.0,
            "account": "Account A"
        },
        {
            "position_id": "pos_pltr_b",
            "instrument_id": "inst_PLTR_Account B",
            "ticker": "PLTR",
            "quantity": 100.0,
            "unit_multiplier": 1.0,
            "original_currency": "USD",
            "current_price_local": usd_price,
            "fx_rate_to_reporting": fx_usd_to_sgd,
            "reporting_market_value": 10000.0,
            "account": "Account B"
        }
    ]);
    for r in &mut runs {
        r.payload
            .as_object_mut()
            .unwrap()
            .insert("valuation_positions".to_string(), val_positions.clone());
    }

    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            ..Default::default()
        },
        Some("ancmp_p80_f5"),
        "SGD",
        "en",
    );
    assert_eq!(
        ps.status, "feasible",
        "normal valuation_positions path must resolve pinned marks: headline={} warnings={:?}",
        ps.headline, ps.warnings
    );
    assert_eq!(ps.proof_status, "verified_pass");
    assert_eq!(ps.feasible_sizes, vec![29.0]);
    let rec = ps.recommended_point.as_ref().unwrap();
    assert!((rec.fee_summary.as_ref().unwrap().total_fee_reporting - 3.0).abs() < 1e-9);
}

/// Failure 6: With S$5,000 opening cash, one unrestricted account, S$100/share, S$3 fee and
/// nonbinding S$2,000 sell-off loss cap, adding 50 shares requires S$5,003 -> MUST REJECT 50,
/// while 49 shares (S$4,903) MUST FIT.
#[test]
fn fail_06_funding_add_50_rejected_and_49_fits_with_3_fee() {
    let mut runs = make_six_runs_with_opening_cash("an_p80_f6", 0.05).to_vec();
    attach_positions(
        &mut runs,
        vec![make_share_position(
            "pos_pltr_add",
            "PLTR",
            300.0,
            Some(100.0),
            "Account A",
            None,
            None,
            "",
        )],
    );
    let add_rules = vec![ComparisonThresholdRule {
        rule_id: "cap_selloff_loss".to_string(),
        label: "Max sell-off loss <= S$2000".to_string(),
        kind: "max_upside_cost".to_string(),
        market_role: Some("selloff".to_string()),
        threshold_value: 2000.0,
        currency: Some("SGD".to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some("<=".to_string()),
        enabled: true,
        ..Default::default()
    }];
    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &add_rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");

    let acct = vec![SizingAccountConfig {
        account_id: "acct_a".to_string(),
        account_label: Some("Account A".to_string()),
        total_shares: 300.0,
        locked_shares: 0.0,
        step_shares: Some(1.0),
        fee_fixed_reporting: Some(3.0),
        unit_price_reporting: Some(100.0),
        ..Default::default()
    }];

    // 50 shares costs S$5,000 + S$3 fee = S$5,003 > S$5,000 opening cash -> MUST REJECT!
    let ps50 = compute_feasible_position_size(
        &runs,
        &mat,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            include_fees: true,
            preview_size: Some(50.0),
            account_constraints: acct.clone(),
            ..Default::default()
        },
        Some("ancmp_p80_f6_50"),
        "SGD",
        "en",
    );
    let pv50 = ps50.selected_preview.as_ref().expect("preview 50");
    assert!(
        !pv50.feasible && !pv50.confirmable,
        "adding 50 shares requires S$5,003 > S$5,000 cash and must be rejected"
    );
    assert!(
        !ps50.feasible_sizes.contains(&50.0),
        "50 shares must not be in feasible_sizes"
    );
    assert!(ps50.multi_market_test_offer.is_none());

    // 49 shares costs S$4,900 + S$3 = S$4,903 <= S$5,000 -> MUST FIT!
    let ps49 = compute_feasible_position_size(
        &runs,
        &mat,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            include_fees: true,
            preview_size: Some(49.0),
            account_constraints: acct,
            ..Default::default()
        },
        Some("ancmp_p80_f6_49"),
        "SGD",
        "en",
    );
    let pv49 = ps49.selected_preview.as_ref().expect("preview 49");
    assert!(
        pv49.feasible && pv49.confirmable,
        "adding 49 shares (S$4,903 <= S$5,000) must pass: reasons={:?}",
        pv49.failed_reasons
    );
    assert!(ps49.multi_market_test_offer.is_some());

    // Multi-account add: Account A has S$2,000 cash (step 1, fee S$3 -> max 19 sh = S$1,903),
    // Account B has S$3,000 cash (step 1, fee S$3 -> max 29 sh = S$2,903) -> total max 48 sh!
    // Never assume cross-account funding to reach 49 shares!
    let multi_add_accts = vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 200.0,
            locked_shares: 0.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(3.0),
            unit_price_reporting: Some(100.0),
            cash_available_reporting: Some(2000.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 100.0,
            locked_shares: 0.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(3.0),
            unit_price_reporting: Some(100.0),
            cash_available_reporting: Some(3000.0),
            ..Default::default()
        },
    ];
    let ps_ma49 = compute_feasible_position_size(
        &runs,
        &mat,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            include_fees: true,
            preview_size: Some(49.0),
            account_constraints: multi_add_accts.clone(),
            ..Default::default()
        },
        Some("ancmp_p80_f6_ma49"),
        "SGD",
        "en",
    );
    assert!(
        !ps_ma49.selected_preview.as_ref().unwrap().feasible,
        "49 shares across S$2,000 + S$3,000 separate accounts cannot cross-fund (max 19+29=48)"
    );
    assert!(ps_ma49.feasible_sizes.contains(&48.0));
    assert!(!ps_ma49.feasible_sizes.contains(&49.0));

    // Multi-account add with omitted per-account cash MUST fail closed (never assume cross-account funding!)
    let mut no_cash_accts = multi_add_accts;
    for a in &mut no_cash_accts {
        a.cash_available_reporting = None;
    }
    let ps_nocash = compute_feasible_position_size(
        &runs,
        &mat,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            include_fees: true,
            account_constraints: no_cash_accts,
            ..Default::default()
        },
        Some("ancmp_p80_f6_nc"),
        "SGD",
        "en",
    );
    assert_eq!(ps_nocash.status, "incomplete");
    assert_eq!(ps_nocash.proof_status, "missing_data");
    assert!(!ps_nocash.confirmable);
}

/// Failure 7: Mixed steps — under S$600/S$360 limits, change A's step to 6 and require 10-share
/// lots. Three lots (30 shares) cannot be supplied because A can supply at most 18 in multiples
/// of 6 (and 0 in multiples of lcm(6,10)=30) and B at most 10.
#[test]
fn fail_07_mixed_steps_a_step_6_and_10_share_lots_infeasible() {
    let rules = vec![rule_floor(600.0), rule_cap(360.0)];
    let (runs, mat) = build_fixture("an_p80_f7", &rules);

    let mut accts = standard_accts(Some(1.0), Some(2.0));
    accts[0].step_shares = Some(6.0);

    let ps = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "lots".to_string(),
            increment: Some(1.0),
            lot_size: Some(10.0),
            include_fees: true,
            account_constraints: accts,
            ..Default::default()
        },
        Some("ancmp_p80_f7"),
        "SGD",
        "en",
    );
    assert_eq!(
        ps.status, "infeasible",
        "3 lots cannot be supplied when A step=6 (avail 20) and B step=1 (avail 10): feasible={:?}",
        ps.feasible_sizes
    );
    assert_eq!(ps.proof_status, "proved_infeasible");
    assert!(ps.feasible_sizes.is_empty());
    assert!(ps.multi_market_test_offer.is_none());
}

/// Failure 8: Unit consistency on a quantity book:
/// (a) 9.8% preview implies 29.4 shares -> must reject (not confirm with zero account legs).
/// (b) S$2,950 preview implies 29.5 shares -> must reject and show reachable neighbors S$2,900
///     and S$3,000 in cash units (never S$29 and S$30), with only S$2,900 meeting both limits.
#[test]
fn fail_08_unit_consistency_9_8_pct_and_2950_cash_neighbors() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let mut runs = make_six_runs("an_p80_f8").to_vec();
    attach_positions(
        &mut runs,
        vec![
            make_share_position(
                "pos_pltr_a",
                "PLTR",
                200.0,
                Some(100.0),
                "Account A",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=180 step_shares=10 fee_fixed=1",
            ),
            make_share_position(
                "pos_pltr_b",
                "PLTR",
                100.0,
                Some(100.0),
                "Account B",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=90 step_shares=1 fee_fixed=2",
            ),
        ],
    );
    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");

    // (a) 9.8% preview on quantity book implies 29.4 shares -> unreachable!
    let ps_pct = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            preview_size: Some(9.8),
            include_fees: true,
            ..Default::default()
        },
        Some("ancmp_p80_f8a"),
        "SGD",
        "en",
    );
    let pv_pct = ps_pct.selected_preview.as_ref().expect("preview 9.8%");
    assert!(
        !pv_pct.feasible && !pv_pct.confirmable,
        "9.8% (29.4 shares) on whole-share quantity book must not pass/confirm"
    );
    assert!(ps_pct.multi_market_test_offer.is_none());

    // Even with include_fees=false, quantity book MUST still reject 9.8% (29.4 shares)!
    let ps_pct_nofee = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            preview_size: Some(9.8),
            include_fees: false,
            ..Default::default()
        },
        Some("ancmp_p80_f8a2"),
        "SGD",
        "en",
    );
    assert!(!ps_pct_nofee.selected_preview.as_ref().unwrap().feasible);
    assert!(ps_pct_nofee.multi_market_test_offer.is_none());

    // Explicit weight_only_research=true keeps purely weight-based research available and clearly labeled!
    let ps_wt_research = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            preview_size: Some(9.8),
            include_fees: false,
            weight_only_research: true,
            ..Default::default()
        },
        Some("ancmp_p80_f8a3"),
        "SGD",
        "en",
    );
    let pv_wt = ps_wt_research.selected_preview.as_ref().unwrap();
    assert!(pv_wt.feasible);
    assert!(pv_wt.account_legs.is_empty());

    // (b) S$2,950 cash preview implies 29.5 shares -> unreachable, nearest cash steps [2900, 3000].
    let ps_cash = compute_feasible_position_size(
        &runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "cash".to_string(),
            increment: Some(50.0),
            preview_size: Some(2950.0),
            include_fees: true,
            ..Default::default()
        },
        Some("ancmp_p80_f8b"),
        "SGD",
        "en",
    );
    let pv_cash = ps_cash.selected_preview.as_ref().expect("preview S$2,950");
    assert!(!pv_cash.feasible && !pv_cash.confirmable);
    assert!(ps_cash.multi_market_test_offer.is_none());
    assert_eq!(
        pv_cash.nearest_valid_steps,
        vec![2900.0, 3000.0],
        "nearest reachable cash neighbors must be [2900.0, 3000.0] (never [29.0, 30.0])"
    );
    // Verify cash unit labeling and only S$2,900 passes both financial limits.
    assert_eq!(ps_cash.feasible_sizes, vec![2900.0]);
    for nb in &ps_cash.neighbor_comparisons {
        assert!(
            !nb.size_display.contains("S$29.00") && !nb.size_display.contains("S$30.00"),
            "must never label 29/30 shares as S$29/S$30: got {}",
            nb.size_display
        );
    }
    let nb_2900 = ps_cash
        .neighbor_comparisons
        .iter()
        .find(|n| (n.size_value - 2900.0).abs() < 1e-6)
        .expect("S$2,900 neighbor present");
    let nb_3000 = ps_cash
        .neighbor_comparisons
        .iter()
        .find(|n| (n.size_value - 3000.0).abs() < 1e-6)
        .expect("S$3,000 neighbor present");
    assert!(nb_2900.feasible, "S$2,900 must meet both limits");
    assert!(!nb_3000.feasible, "S$3,000 must fail rebound cap");
}

/// Failure 9: Objective scoring with non-monotonic fee jump:
/// A has 28 unrestricted shares at S$0 fee; B has 272 at S$35 fixed; both step 1. Limits S$600/S$380.
/// Feasible sizes are [27, 28, 29]. max_selloff_protection MUST pick 28 (S$637.09 vs S$624.85 at 29),
/// smallest_change MUST pick 27, and largest_change MUST pick 29.
#[test]
fn fail_09_objective_max_selloff_protection_picks_28_over_29_fee_jump() {
    let rules = vec![rule_floor(600.0), rule_cap(380.0)];
    let (runs, mat) = build_fixture("an_p80_f9", &rules);

    let accts = vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 28.0,
            locked_shares: 0.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(0.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 272.0,
            locked_shares: 0.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(35.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ];

    let run_obj = |obj: &str| {
        compute_feasible_position_size(
            &runs,
            &mat,
            &rules,
            &PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: "shares".to_string(),
                objective: obj.to_string(),
                increment: Some(1.0),
                include_fees: true,
                account_constraints: accts.clone(),
                ..Default::default()
            },
            Some("ancmp_p80_f9"),
            "SGD",
            "en",
        )
    };

    let ps_max = run_obj("max_selloff_protection");
    assert_eq!(ps_max.status, "feasible");
    assert_eq!(ps_max.feasible_sizes, vec![27.0, 28.0, 29.0]);
    let rec_max = ps_max.recommended_point.as_ref().expect("rec max");
    assert!(
        (rec_max.size_value - 28.0).abs() < 1e-9,
        "max_selloff_protection must select 28 (protects S$637.09 vs S$624.85 at 29), got {}",
        rec_max.size_value
    );
    assert!(
        (rec_max.per_market_effects[1].delta_reporting.unwrap() - 637.093670684399).abs() < 1e-3
    );

    let ps_min = run_obj("smallest_change");
    assert!(
        (ps_min.recommended_point.as_ref().unwrap().size_value - 27.0).abs() < 1e-9,
        "smallest_change must select 27"
    );

    let ps_lrg = run_obj("largest_change");
    assert!(
        (ps_lrg.recommended_point.as_ref().unwrap().size_value - 29.0).abs() < 1e-9,
        "largest_change must select 29"
    );
    assert!(
        ps_max.non_monotonic_note.is_some(),
        "fee jump causing 29 sh to protect less than 28 sh should surface non_monotonic_note"
    );
}

// =========================================================================
// Section 1 Exhaustive Oracle + Budget Bounds
// =========================================================================

/// Independent brute-force solver over all valid integer account splits `(d_0, d_1, ...)`
/// verifying exact agreement with `compute_feasible_position_size` across gaps, ties,
/// non-monotonic fee jumps, mixed step/lot intersections, and bounded-incomplete searches.
#[test]
fn section1_exhaustive_oracle_gaps_ties_fee_jumps_and_budget_bounds() {
    let rules_600_380 = vec![rule_floor(600.0), rule_cap(380.0)];
    let (runs, mat) = build_fixture("an_p80_oracle", &rules_600_380);

    // Exhaustive oracle for 2-account trim on the frozen 300-share PLTR fixture.
    let brute_force_2acct = |a_avail: usize,
                             a_step: usize,
                             a_fee: f64,
                             b_avail: usize,
                             b_step: usize,
                             b_fee: f64,
                             floor: f64,
                             cap: f64|
     -> Vec<(usize, f64, f64, f64, usize, usize)> {
        // For each total k, pick minimum-fee split (lexicographic tie-break).
        let mut best_by_k: HashMap<usize, (f64, usize, usize)> = HashMap::new();
        let mut da = 0;
        while da <= a_avail {
            let mut db = 0;
            while db <= b_avail {
                let k = da + db;
                let fee = (if da > 0 { a_fee } else { 0.0 }) + (if db > 0 { b_fee } else { 0.0 });
                let entry = best_by_k
                    .entry(k)
                    .or_insert((f64::INFINITY, usize::MAX, usize::MAX));
                if fee < entry.0 - 1e-9
                    || ((fee - entry.0).abs() <= 1e-9 && (da, db) < (entry.1, entry.2))
                {
                    *entry = (fee, da, db);
                }
                db += b_step;
            }
            da += a_step;
        }
        let mut feasible = Vec::new();
        let mut ks: Vec<usize> = best_by_k.keys().copied().collect();
        ks.sort();
        for k in ks {
            let (fee, da, db) = best_by_k[&k];
            let scale = (k as f64 / 300.0) / 0.10;
            let e0 = scale * EFF_ORIG_SGD - fee;
            let e1 = scale * EFF_EDIT_SGD - fee;
            let e2 = scale * EFF_REBOUND_SGD - fee;
            if e0 + 1e-9 >= floor && e1 + 1e-9 >= floor && (-e2).max(0.0) <= cap + 1e-9 {
                feasible.push((k, e0.min(e1), -e2, fee, da, db));
            }
        }
        feasible
    };

    // Case 1: Non-monotonic fee jump (A 28 @ S$0, B 272 @ S$35)
    let oracle_jump = brute_force_2acct(28, 1, 0.0, 272, 1, 35.0, 600.0, 380.0);
    let expected_ks: Vec<f64> = oracle_jump.iter().map(|r| r.0 as f64).collect();
    let expected_best_prot = oracle_jump
        .iter()
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .unwrap()
        .0 as f64;
    let expected_min_cost = oracle_jump
        .iter()
        .min_by(|x, y| x.2.total_cmp(&y.2))
        .unwrap()
        .0 as f64;

    let accts_jump = vec![
        SizingAccountConfig {
            account_id: "acct_a".into(),
            total_shares: 28.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(0.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".into(),
            total_shares: 272.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(35.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ];
    for (obj, exp_val) in [
        ("smallest_change", expected_ks[0]),
        ("largest_change", *expected_ks.last().unwrap()),
        ("max_selloff_protection", expected_best_prot),
        ("min_rebound_cost", expected_min_cost),
    ] {
        let ps = compute_feasible_position_size(
            &runs,
            &mat,
            &rules_600_380,
            &PositionSizingRequest {
                ticker: Some("PLTR".into()),
                proceeds_ticker: Some("CASH-USD".into()),
                size_unit: "shares".into(),
                objective: obj.into(),
                increment: Some(1.0),
                include_fees: true,
                account_constraints: accts_jump.clone(),
                ..Default::default()
            },
            None,
            "SGD",
            "en",
        );
        assert_eq!(
            ps.feasible_sizes, expected_ks,
            "oracle feasible set mismatch for {obj}"
        );
        assert!(
            (ps.recommended_point.as_ref().unwrap().size_value - exp_val).abs() < 1e-9,
            "oracle objective mismatch for {obj}: expected {exp_val}, got {}",
            ps.recommended_point.as_ref().unwrap().size_value
        );
    }

    // Case 2: Gaps + equal-fee ties (A avail 24 step 6 fee S$2; B avail 24 step 6 fee S$2; lot 4 -> lcm(6,4)=12!)
    let oracle_gap = brute_force_2acct(24, 12, 2.0, 24, 12, 2.0, 0.0, 1000.0);
    let loose_rules = vec![rule_floor(0.0), rule_cap(1000.0)];
    let mat_loose = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &loose_rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let ps_gap = compute_feasible_position_size(
        &runs,
        &mat_loose,
        &loose_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".into()),
            proceeds_ticker: Some("CASH-USD".into()),
            size_unit: "lots".into(),
            increment: Some(1.0),
            lot_size: Some(4.0),
            include_fees: true,
            preview_size: Some(6.0), // 24 shares -> 3 splits possible: (24,0) fee S$2, (0,24) fee S$2 (tied!), (12,12) fee S$4
            account_constraints: vec![
                SizingAccountConfig {
                    account_id: "acct_a".into(),
                    total_shares: 150.0,
                    locked_shares: 126.0,
                    step_shares: Some(6.0),
                    fee_fixed_reporting: Some(2.0),
                    unit_price_reporting: Some(100.0),
                    ..Default::default()
                },
                SizingAccountConfig {
                    account_id: "acct_b".into(),
                    total_shares: 150.0,
                    locked_shares: 126.0,
                    step_shares: Some(6.0),
                    fee_fixed_reporting: Some(2.0),
                    unit_price_reporting: Some(100.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    let expected_lots: Vec<f64> = oracle_gap.iter().map(|r| (r.0 as f64) / 4.0).collect();
    assert_eq!(ps_gap.feasible_sizes, expected_lots);
    let pv6 = ps_gap.selected_preview.as_ref().unwrap();
    assert!(pv6.feasible);
    assert!((pv6.fee_summary.as_ref().unwrap().total_fee_reporting - 2.0).abs() < 1e-9);
    assert!(
        !pv6.tied_account_splits.is_empty(),
        "equal-fee (24,0) vs (0,24) tie must be disclosed"
    );

    // Case 3: Search stopped by state/work budget -> MUST report bounded_incomplete honestly (never proved_infeasible / verified_pass)!
    let ps_bounded = compute_feasible_position_size(
        &runs,
        &mat_loose,
        &loose_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".into()),
            proceeds_ticker: Some("CASH-USD".into()),
            size_unit: "shares".into(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: vec![SizingAccountConfig {
                account_id: "acct_huge".into(),
                total_shares: 60_000.0, // > MAX_DP_STATES (50,000)
                locked_shares: 0.0,
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(1.0),
                unit_price_reporting: Some(0.5), // 60,000 * 0.5 = S$30,000 sleeve
                ..Default::default()
            }],
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_bounded.search_coverage, "bounded_incomplete");
    assert_ne!(ps_bounded.proof_status, "verified_pass");
    assert_ne!(ps_bounded.proof_status, "proved_infeasible");
    assert!(ps_bounded.work_steps_evaluated.unwrap_or(0) > 0);
}

fn offer_parent_ids(offer: &nami_core::analysis::MultiMarketTestOffer) -> Vec<String> {
    offer
        .child_market_plans
        .iter()
        .map(|p| p.parent_run_id.clone())
        .collect()
}

// =========================================================================
// Section 2 Service, Reload, Follow-Up, Verification, Conflict & MCP Tests
// =========================================================================

/// Build 6 deterministic runs whose P&Ls come directly from `evaluate_shocks_for_portfolio`
/// on `Phase79Market`, so linear sizing previews agree with engine recomputation to < 1e-6!
pub(super) async fn make_engine_consistent_six_runs(
    state: &AppState,
    analysis_id: &str,
    positions: Vec<PositionRecord>,
) -> Vec<AnalysisRunRecord> {
    let full_w = IndexMap::from([
        ("PLTR".to_string(), 0.30),
        ("NVDA".to_string(), 0.30),
        ("MSFT".to_string(), 0.25),
        ("VTI".to_string(), 0.15),
    ]);
    let trim_w = IndexMap::from([
        ("PLTR".to_string(), 0.27),
        ("NVDA".to_string(), 0.30),
        ("MSFT".to_string(), 0.25),
        ("VTI".to_string(), 0.15),
        ("CASH-USD".to_string(), 0.03),
    ]);
    let pinned_dt = NaiveDate::from_ymd_opt(2026, 12, 11);
    type EngineRunSpec<'a> = (
        &'a str,
        Option<&'a str>,
        &'a str,
        bool,
        IndexMap<String, f64>,
        Vec<&'a str>,
    );
    let specs: [EngineRunSpec<'_>; 6] = [
        (
            "anrun_a",
            None,
            "AI Capex Unwind (Original)",
            false,
            shocks_ai_capex(),
            vec![],
        ),
        (
            "anrun_b",
            Some("anrun_a"),
            "Rates & FX Edit",
            false,
            shocks_rates_fx_edit(),
            vec!["USDJPY", "TNX"],
        ),
        (
            "anrun_c",
            Some("anrun_a"),
            "PLTR -10% Trim (Orig)",
            true,
            shocks_ai_capex(),
            vec![],
        ),
        (
            "anrun_d",
            Some("anrun_b"),
            "PLTR -10% Trim (Edit)",
            true,
            shocks_rates_fx_edit(),
            vec!["USDJPY", "TNX"],
        ),
        (
            "anrun_f",
            Some("anrun_a"),
            "Synthetic Rebound (Full)",
            false,
            shocks_synthetic_rebound(),
            vec![],
        ),
        (
            "anrun_g",
            Some("anrun_f"),
            "Synthetic Rebound (Trim)",
            true,
            shocks_synthetic_rebound(),
            vec![],
        ),
    ];

    let mut out = Vec::with_capacity(6);
    for (id, parent, label, is_trim, shocks, locks) in specs {
        let w = if is_trim {
            trim_w.clone()
        } else {
            full_w.clone()
        };
        let pf = nami_core::portfolio::Portfolio::new(
            "Synthetic SGD Book".to_string(),
            label.to_string(),
            w.clone(),
            Some("SPY".to_string()),
        )
        .unwrap();
        let outcome = nami_llm::evaluate_shocks_for_portfolio(
            &state.deps,
            &pf,
            &shocks,
            None,
            false,
            4.0,
            pinned_dt,
        )
        .await
        .unwrap();
        let by_tk: Vec<(&str, f64)> = w
            .keys()
            .map(|k| {
                let v = outcome.pnl.by_ticker_total.get(k).copied().unwrap_or(0.0);
                (k.as_str(), v)
            })
            .collect();
        let w_vec: Vec<(&str, f64)> = w.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        let mut r = build_run(
            analysis_id,
            id,
            parent,
            label,
            if parent.is_none() {
                AnalysisOperationKind::Origin
            } else {
                AnalysisOperationKind::Branch
            },
            w_vec,
            shocks,
            locks,
            by_tk,
        );
        r.effective_factor_date = Some(outcome.factor_date.clone());
        r.effective_factor_observation_end = Some(outcome.factor_date.clone());
        r.resolved_positions = positions.clone();
        r.holdings_basis = "actual_quantities".to_string();
        // Attach parent valuation_positions & stale risk_analytics so we can verify child rebuilds/invalidates them!
        r.payload.as_object_mut().unwrap().insert(
            "valuation_positions".to_string(),
            json!([
                {
                    "position_id": "pos_pltr_a",
                    "instrument_id": "inst_PLTR_Account A",
                    "ticker": "PLTR",
                    "quantity": 200.0,
                    "unit_multiplier": 1.0,
                    "original_currency": "SGD",
                    "current_price_local": 100.0,
                    "fx_rate_to_reporting": 1.0,
                    "reporting_market_value": 20000.0,
                    "account": "Account A"
                },
                {
                    "position_id": "pos_pltr_b",
                    "instrument_id": "inst_PLTR_Account B",
                    "ticker": "PLTR",
                    "quantity": 100.0,
                    "unit_multiplier": 1.0,
                    "original_currency": "SGD",
                    "current_price_local": 100.0,
                    "fx_rate_to_reporting": 1.0,
                    "reporting_market_value": 10000.0,
                    "account": "Account B"
                }
            ]),
        );
        r.payload.as_object_mut().unwrap().insert(
            "risk_analytics".to_string(),
            json!({ "stale_parent_marker": true }),
        );
        out.push(r);
    }
    out
}

fn standard_positions() -> Vec<PositionRecord> {
    vec![
        make_share_position(
            "pos_pltr_a",
            "PLTR",
            200.0,
            Some(100.0),
            "Account A",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=180 step_shares=10 fee_fixed=1",
        ),
        make_share_position(
            "pos_pltr_b",
            "PLTR",
            100.0,
            Some(100.0),
            "Account B",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=90 step_shares=1 fee_fixed=2",
        ),
    ]
}

/// Section 2A: Confirm the S$3 control on a deterministic agreeing fixture, reload child from
/// storage, verify updated positions/cash/NAV/invalidated parent analytics/untouched parents,
/// ask "How many shares are left in each account, and can I trim another two?" (0 new runs),
/// block explicit 2-share edit (422), verify net scenario effects & margins, and prove
/// SGD -> JPY -> SGD round-trip INCLUDING confirming the SGD preview in JPY!
#[tokio::test]
async fn section2_saved_child_reconciliation_reload_followup_and_jpy_roundtrip() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    let runs = make_engine_consistent_six_runs(&state, "an_p80_s2a", standard_positions()).await;
    // Derive threshold limits from the synthetic engine's actual 10% trim effects so ONLY 29 shares fits!
    let eff_a_10 = (runs[2].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap()
        - runs[0].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap())
        * 100_000.0;
    let eff_b_10 = (runs[3].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap()
        - runs[1].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap())
        * 100_000.0;
    let eff_f_10 = (runs[5].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap()
        - runs[4].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap())
        * 100_000.0;
    let weaker_selloff_10 = eff_a_10.min(eff_b_10);
    // Pick floor strictly between 28 shares net (28/30*weaker - 3) and 29 shares net (29/30*weaker - 3),
    // and cap strictly between 29 shares rebound cost and 30 shares rebound cost!
    let floor_val = (((28.5 / 30.0) * weaker_selloff_10 - 3.0) * 100.0).round() / 100.0;
    let reb_cost_10 = (-eff_f_10).max(0.0);
    let cap_val = (((29.5 / 30.0) * reb_cost_10 + 3.0) * 100.0).round() / 100.0;
    let rules = vec![rule_floor(floor_val), rule_cap(cap_val)];

    let cmp_id = seed_runs_with_rules(&state, "an_p80_s2a", runs.clone(), rules.clone()).await;

    // 1. Preview 29 shares (S$3 total fee: A -20, B -9) via ask_analysis (0 new runs!)
    let pre = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest whole-share trim of PLTR after fees? No new runs."
                .to_string(),
            analysis_id: Some("an_p80_s2a".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            client_tab_id: Some("tab-s2a".to_string()),
            sizing_request: Some(PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: "shares".to_string(),
                increment: Some(1.0),
                include_fees: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps = pre
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert_eq!(ps.status, "feasible");
    assert_eq!(ps.feasible_sizes, vec![29.0]);
    let offer = ps
        .multi_market_test_offer
        .as_ref()
        .expect("confirmable offer");
    let pv_id = offer.preview_id.clone().expect("preview_id");
    let pv_dig = offer.preview_digest.clone().expect("preview_digest");
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p80_s2a"))
            .await
            .unwrap()
            .len(),
        6
    );

    // 2. Confirm across all 3 markets!
    let exec = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: Some(pv_id.clone()),
            preview_digest: Some(pv_dig.clone()),
            expected_settings_version: offer.settings_version,
            parent_run_ids: offer_parent_ids(offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_s2a_sgd".to_string()),
        },
    )
    .await
    .unwrap();

    assert_eq!(
        exec.verification_status, "verified",
        "deterministic fixture must verify cleanly: {}",
        exec.verification_summary
    );
    assert!(exec.partial_failures.is_empty());
    assert_eq!(exec.created_runs.len(), 3);
    assert_eq!(exec.predicted_vs_actual.len(), 3);
    for row in &exec.predicted_vs_actual {
        assert_eq!(row.status, "verified");
        assert!(row.within_tolerance);
        assert!(!row.limit_flipped);
        assert!(
            row.discrepancy_reporting.unwrap().abs() < 1e-4,
            "expected exact agreement, got {:?}",
            row
        );
        assert!((row.explicit_fee_reporting.unwrap() - 3.0).abs() < 1e-9);
    }

    // 3. Reload child directly from store (simulate fresh load!) and check positions, cash, balance_sheet_after,
    //    rebuilt valuation_positions, invalidated stale risk_analytics, and untouched parent!
    let child_a_id = exec.created_runs[0].run_id.clone();
    let reloaded = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &child_a_id)
        .await
        .unwrap()
        .expect("reloaded child");
    let pos_a = reloaded
        .resolved_positions
        .iter()
        .find(|p| p.account.as_deref() == Some("Account A"))
        .unwrap();
    let pos_b = reloaded
        .resolved_positions
        .iter()
        .find(|p| p.account.as_deref() == Some("Account B"))
        .unwrap();
    let cash_rows: Vec<&PositionRecord> = reloaded
        .resolved_positions
        .iter()
        .filter(|p| p.ticker == "CASH-USD")
        .collect();
    assert_eq!(
        cash_rows.len(),
        2,
        "Per-account settlement must credit Account A (S$1,999) and Account B (S$898) separately"
    );
    let cash_a = cash_rows
        .iter()
        .find(|p| p.account.as_deref() == Some("Account A"))
        .expect("Account A cash row");
    let cash_b = cash_rows
        .iter()
        .find(|p| p.account.as_deref() == Some("Account B"))
        .expect("Account B cash row");
    assert!(
        (cash_a.quantity - 1999.0).abs() < 1e-9,
        "Account A net cash proceeds must be S$1,999, got {}",
        cash_a.quantity
    );
    assert!(
        (cash_b.quantity - 898.0).abs() < 1e-9,
        "Account B net cash proceeds must be S$898, got {}",
        cash_b.quantity
    );
    let total_cash: f64 = cash_rows.iter().map(|p| p.quantity).sum();
    assert!(
        (pos_a.quantity - 180.0).abs() < 1e-9,
        "Account A ending shares must be 180"
    );
    assert!(
        (pos_b.quantity - 91.0).abs() < 1e-9,
        "Account B ending shares must be 91"
    );
    assert!(
        (total_cash - 2897.0).abs() < 1e-9,
        "Total net cash proceeds must be S$2,897, got {total_cash}"
    );
    let bsa = &reloaded.payload["balance_sheet_after"];
    assert!((bsa["opening_nav_reporting"].as_f64().unwrap() - 100_000.0).abs() < 1e-9);
    assert!((bsa["explicit_fee_reporting"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    assert!((bsa["net_cash_delta_reporting"].as_f64().unwrap() - 2897.0).abs() < 1e-9);
    assert!((bsa["post_fee_nav_reporting"].as_f64().unwrap() - 99_997.0).abs() < 1e-9);
    assert!(
        reloaded.payload.get("risk_analytics").is_none(),
        "stale parent risk_analytics must be stripped"
    );
    let vps = reloaded.payload["valuation_positions"].as_array().unwrap();
    assert!((vps[0]["quantity"].as_f64().unwrap() - 180.0).abs() < 1e-9);
    assert!((vps[1]["quantity"].as_f64().unwrap() - 91.0).abs() < 1e-9);
    let prov = reloaded.sizing_provenance().expect("sizing provenance");
    assert!(prov.verified_account_level);
    assert!(prov.inherited_analytics_invalidated);
    assert!(prov.actual_net_delta_reporting.is_some());

    // Original parent A MUST remain untouched (200 / 100 shares, risk_analytics intact)!
    let parent_a = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, "anrun_a")
        .await
        .unwrap()
        .unwrap();
    assert!((parent_a.resolved_positions[0].quantity - 200.0).abs() < 1e-9);
    assert!((parent_a.resolved_positions[1].quantity - 100.0).abs() < 1e-9);
    assert!(parent_a.payload.get("risk_analytics").is_some());

    // 4. Ask "How many shares are left in each account, and can I trim another two?" on reloaded child (0 new runs!)
    let count_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p80_s2a"))
        .await
        .unwrap()
        .len();
    let inv_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "How many shares are left in each account, and can I trim another two?"
                .to_string(),
            analysis_id: Some("an_p80_s2a".to_string()),
            run_id: Some(child_a_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let count_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p80_s2a"))
        .await
        .unwrap()
        .len();
    assert_eq!(
        count_before, count_after,
        "inventory follow-up must create 0 new runs"
    );
    assert!(
        inv_resp.answer_markdown.contains("180"),
        "must report Account A = 180: {}",
        inv_resp.answer_markdown
    );
    assert!(
        inv_resp.answer_markdown.contains("91"),
        "must report Account B = 91: {}",
        inv_resp.answer_markdown
    );
    assert!(
        inv_resp.answer_markdown.contains("271"),
        "must report total 271: {}",
        inv_resp.answer_markdown
    );
    assert!(
        inv_resp.answer_markdown.contains("**1**")
            || inv_resp.answer_markdown.contains("1 unlocked"),
        "must report 1 unlocked: {}",
        inv_resp.answer_markdown
    );
    assert!(
        inv_resp.answer_markdown.contains("**No**"),
        "must reject trimming another 2 shares: {}",
        inv_resp.answer_markdown
    );

    // Also verify asking via `new_comparison_id` (without explicit run_id) resolves the reloaded child!
    let new_cmp_id = exec
        .new_comparison
        .as_ref()
        .unwrap()
        .comparison_id
        .clone()
        .unwrap();
    let inv_via_cmp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "How many shares are left in each account, and can I trim another two?"
                .to_string(),
            analysis_id: Some("an_p80_s2a".to_string()),
            comparison_id: Some(new_cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        inv_via_cmp.answer_markdown.contains("180")
            && inv_via_cmp.answer_markdown.contains("91")
            && inv_via_cmp.answer_markdown.contains("**No**")
    );

    // Explicit trim mutation "Trim another 2 shares of PLTR" on reloaded child MUST fail with 422 (0 new runs)!
    let edit_err = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Trim another 2 shares of PLTR".to_string(),
            analysis_id: Some("an_p80_s2a".to_string()),
            run_id: Some(child_a_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await;
    assert!(
        edit_err.is_err(),
        "attempting to trim 2 shares when only 1 is unlocked must fail closed"
    );
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p80_s2a"))
            .await
            .unwrap()
            .len(),
        count_after
    );

    // 5. Verify new_comparison net effects, threshold pass, and SGD -> JPY -> SGD round-trip!
    let cmp_sgd = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(new_cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            language: Some("en".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        cmp_sgd
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .overall_status,
        "pass"
    );
    let cmp_jpy = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(new_cmp_id.clone()),
            reporting_currency: Some("JPY".to_string()),
            language: Some("ja".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(cmp_jpy.reporting_currency, "JPY");
    assert_eq!(
        cmp_jpy
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .overall_status,
        "pass"
    );
    let cmp_sgd2 = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(new_cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            language: Some("en".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        (cmp_sgd.matrix.as_ref().unwrap().portfolio_effects_by_col[0]
            .delta_reporting
            .unwrap()
            - cmp_sgd2.matrix.as_ref().unwrap().portfolio_effects_by_col[0]
                .delta_reporting
                .unwrap())
        .abs()
            < 1e-6
    );

    // 6. Confirm the SAME SGD preview when `reporting_currency = "JPY"` -> MUST reconcile cleanly in JPY!
    let exec_jpy = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: Some(pv_id),
            preview_digest: Some(pv_dig),
            expected_settings_version: offer.settings_version,
            parent_run_ids: offer_parent_ids(offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares (JPY view)".to_string(),
            reporting_currency: Some("JPY".to_string()),
            lang: "ja".to_string(),
            request_id: Some("req_s2a_jpy".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        exec_jpy.verification_status, "verified",
        "confirming SGD preview in JPY must preserve economics via pinned FX: {}",
        exec_jpy.verification_summary
    );
    for row in &exec_jpy.predicted_vs_actual {
        assert_eq!(row.currency.as_deref(), Some("JPY"));
        assert!(row.within_tolerance);
        assert!(row.discrepancy_reporting.unwrap().abs() < 1e-2);
    }
    assert_eq!(
        gemini_calls.load(Ordering::SeqCst),
        0,
        "$0 AI spend invariant"
    );
}

/// Section 2B: Honest verification status: deliberately divergent engine result vs tiny limit flip
/// vs legacy weights-only request (must NEVER claim "Engine-verified" or inherit account verification!).
#[tokio::test]
async fn section2_honest_verification_divergent_engine_limit_flip_and_legacy() {
    let state = build_state();
    // Frozen Dec-11 runs paired with synthetic Phase79Market -> deliberately divergent engine!
    let mut runs = make_six_runs("an_p80_div").to_vec();
    attach_positions(&mut runs, standard_positions());
    let cmp_id = seed_runs_with_rules(
        &state,
        "an_p80_div",
        runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;

    let pre = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Find smallest whole-share PLTR trim after fees. No new runs.".to_string(),
            analysis_id: Some("an_p80_div".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            sizing_request: Some(PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: "shares".to_string(),
                increment: Some(1.0),
                include_fees: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let offer = pre
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .unwrap()
        .clone();

    let exec_div = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer.preview_id.clone(),
            preview_digest: offer.preview_digest.clone(),
            expected_settings_version: offer.settings_version,
            parent_run_ids: offer_parent_ids(&offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_div_1".to_string()),
        },
    )
    .await
    .unwrap();

    // Divergent engine MUST NEVER claim "verified" or "Engine-verified"!
    assert_ne!(exec_div.verification_status, "verified");
    assert!(
        exec_div.verification_status == "limit_flipped"
            || exec_div.verification_status == "verified_with_discrepancies",
        "unexpected status: {}",
        exec_div.verification_status
    );
    assert!(
        !exec_div.summary_markdown.contains("Engine-verified"),
        "must never print unconditional Engine-verified on discrepancy: {}",
        exec_div.summary_markdown
    );
    assert!(exec_div
        .predicted_vs_actual
        .iter()
        .any(|r| !r.within_tolerance && r.cause.is_some() && r.recovery_action.is_some()));

    // Legacy weights-only execution (no preview_id) MUST return "unverified_legacy" and verified_account_level=false!
    let exec_legacy = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id),
            preview_id: None,
            preview_digest: None,
            expected_settings_version: None,
            parent_run_ids: offer_parent_ids(&offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Legacy weights test".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_legacy_1".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(exec_legacy.verification_status, "unverified_legacy");
    assert!(!exec_legacy.summary_markdown.contains("Engine-verified"));
    for cr in &exec_legacy.created_runs {
        let prov = cr.sizing_provenance().expect("legacy provenance");
        assert!(
            !prov.verified_account_level,
            "legacy weights-only must NEVER inherit verified_account_level"
        );
    }
    assert!(exec_legacy
        .predicted_vs_actual
        .iter()
        .all(|r| r.status == "missing_prediction"));
}

/// Section 2C: Plan binding & conflict guards:
/// - S$1+S$2 vs S$1+S$3 (same weights, different fees): reused request_id -> 409; new ID -> distinct child!
/// - Two distinct equal-fee splits (Acct X 29 @ S$3 vs Acct X 15 + Acct Y 14 @ S$1.50+S$1.50): distinct digests & children!
/// - Simulated process restart (clearing in-memory review cache) -> durable preview recovery works!
/// - Partial failure resume -> reuses 2 existing children and runs ONLY the 1 missing market!
/// - Expired preview -> 409; edit after preview -> 409; two-tab isolation preserved!
#[tokio::test]
async fn section2_plan_binding_conflict_guards_process_restart_and_partial_resume() {
    let state = build_state();
    let runs = make_engine_consistent_six_runs(&state, "an_p80_s2c", standard_positions()).await;
    let cmp_id = seed_runs_with_rules(
        &state,
        "an_p80_s2c",
        runs,
        vec![rule_floor(0.0), rule_cap(10_000.0)],
    )
    .await;

    let preview_plan = |accts: Vec<SizingAccountConfig>, tab: &str| {
        let st = &state;
        let cid = cmp_id.clone();
        let tab_owned = tab.to_string();
        async move {
            let resp = ask_analysis(
                st,
                DEFAULT_ANALYSIS_OWNER,
                AskAnalysisInput {
                    prompt: "Preview 29 shares of PLTR after fees. No new runs.".to_string(),
                    analysis_id: Some("an_p80_s2c".to_string()),
                    comparison_id: Some(cid),
                    reporting_currency: Some("SGD".to_string()),
                    client_tab_id: Some(tab_owned),
                    sizing_request: Some(PositionSizingRequest {
                        ticker: Some("PLTR".to_string()),
                        proceeds_ticker: Some("CASH-USD".to_string()),
                        size_unit: "shares".to_string(),
                        increment: Some(1.0),
                        preview_size: Some(29.0),
                        include_fees: true,
                        account_constraints: accts,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            resp.comparison
                .unwrap()
                .position_sizing
                .unwrap()
                .multi_market_test_offer
                .expect("confirmable offer")
        }
    };

    // 1. Plan 1: S$1 + S$2 (fee S$3)
    let offer_1_2 = preview_plan(standard_accts(Some(1.0), Some(2.0)), "tab-1").await;
    let exec_1_2 = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer_1_2.preview_id.clone(),
            preview_digest: offer_1_2.preview_digest.clone(),
            expected_settings_version: offer_1_2.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_2),
            proposed_weights: offer_1_2.proposed_weights.clone(),
            size_label: "Trim 29 sh (S$1+S$2)".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_plan_shared".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(exec_1_2.verification_status, "verified");

    // 2. Plan 2: S$1 + S$3 (fee S$4, SAME weights!)
    let offer_1_3 = preview_plan(standard_accts(Some(1.0), Some(3.0)), "tab-1").await;
    assert_ne!(offer_1_2.account_plan_digest, offer_1_3.account_plan_digest);
    // Reusing `req_plan_shared` for a changed fee schedule MUST return 409 Conflict!
    let conflict_fee = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer_1_3.preview_id.clone(),
            preview_digest: offer_1_3.preview_digest.clone(),
            expected_settings_version: offer_1_3.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_3),
            proposed_weights: offer_1_3.proposed_weights.clone(),
            size_label: "Trim 29 sh (S$1+S$3)".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_plan_shared".to_string()),
        },
    )
    .await;
    assert!(
        conflict_fee.is_err(),
        "reused request_id with different fees must conflict"
    );

    // New request_id creates DISTINCT children (NEVER reuses S$1+S$2 children!)
    let exec_1_3 = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer_1_3.preview_id.clone(),
            preview_digest: offer_1_3.preview_digest.clone(),
            expected_settings_version: offer_1_3.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_3),
            proposed_weights: offer_1_3.proposed_weights.clone(),
            size_label: "Trim 29 sh (S$1+S$3)".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_plan_1_3".to_string()),
        },
    )
    .await
    .unwrap();
    assert_ne!(
        exec_1_2.created_runs[0].run_id,
        exec_1_3.created_runs[0].run_id
    );
    assert!(
        (exec_1_3.created_runs[0]
            .sizing_provenance()
            .unwrap()
            .fee_summary
            .unwrap()
            .total_fee_reporting
            - 4.0)
            .abs()
            < 1e-9
    );

    // 3. Two distinct equal-fee splits (both S$3 total fee, same weights, different account splits!)
    let split_x_only = preview_plan(
        vec![
            SizingAccountConfig {
                account_id: "acct_x".into(),
                total_shares: 200.0,
                locked_shares: 0.0,
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(3.0),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
            SizingAccountConfig {
                account_id: "acct_y".into(),
                total_shares: 100.0,
                locked_shares: 100.0,
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(3.0),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
        ],
        "tab-1",
    )
    .await;
    let split_x_y = preview_plan(
        vec![
            SizingAccountConfig {
                account_id: "acct_x".into(),
                total_shares: 200.0,
                locked_shares: 185.0, // max 15
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(1.5),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
            SizingAccountConfig {
                account_id: "acct_y".into(),
                total_shares: 100.0,
                locked_shares: 0.0, // supplies 14
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(1.5),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
        ],
        "tab-1",
    )
    .await;
    assert_ne!(
        split_x_only.account_plan_digest,
        split_x_y.account_plan_digest
    );
    let exec_sx = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: split_x_only.preview_id.clone(),
            preview_digest: split_x_only.preview_digest.clone(),
            expected_settings_version: split_x_only.settings_version,
            parent_run_ids: offer_parent_ids(&split_x_only),
            proposed_weights: split_x_only.proposed_weights.clone(),
            size_label: "Split X 29".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_split_x".to_string()),
        },
    )
    .await
    .unwrap();
    let exec_sxy = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: split_x_y.preview_id.clone(),
            preview_digest: split_x_y.preview_digest.clone(),
            expected_settings_version: split_x_y.settings_version,
            parent_run_ids: offer_parent_ids(&split_x_y),
            proposed_weights: split_x_y.proposed_weights.clone(),
            size_label: "Split X15+Y14".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_split_xy".to_string()),
        },
    )
    .await
    .unwrap();
    assert_ne!(
        exec_sx.created_runs[0].run_id, exec_sxy.created_runs[0].run_id,
        "distinct equal-fee splits must NOT reuse the same child run"
    );

    // 4. Process-restart durable preview recovery: clone AppState with a BRAND-NEW empty
    //    `analysis_review_cache` sharing only `state.store`!
    let mut restarted = build_state();
    restarted.store = state.store.clone();
    // Legitimate retry of `req_plan_shared` after restart MUST recover preview durably & return idempotent hit!
    let retry_after_restart = execute_multi_market_size_test(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer_1_2.preview_id.clone(),
            preview_digest: offer_1_2.preview_digest.clone(),
            expected_settings_version: offer_1_2.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_2),
            proposed_weights: offer_1_2.proposed_weights.clone(),
            size_label: "Trim 29 sh (S$1+S$2)".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_plan_shared".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(retry_after_restart.idempotent_hits, 3);
    assert_eq!(
        retry_after_restart.created_runs[0].run_id,
        exec_1_2.created_runs[0].run_id
    );

    // 5. Partial-failure resume: run only parents [0, 1] with `req_partial`, then retry all 3 parents
    //    with the SAME `req_partial` -> reuses 2 existing runs and creates ONLY market 3!
    let p_all = offer_parent_ids(&offer_1_2);
    let partial_step1 = execute_multi_market_size_test(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: None, // seed two markets under req_partial
            preview_digest: None,
            expected_settings_version: None,
            parent_run_ids: vec![p_all[0].clone(), p_all[1].clone()],
            proposed_weights: offer_1_2.proposed_weights.clone(),
            size_label: "Partial resume test".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_partial".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(partial_step1.created_runs.len(), 2);
    let partial_step2 = execute_multi_market_size_test(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: None,
            preview_digest: None,
            expected_settings_version: None,
            parent_run_ids: p_all.clone(),
            proposed_weights: offer_1_2.proposed_weights.clone(),
            size_label: "Partial resume test".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_partial".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        partial_step2.idempotent_hits, 2,
        "must reuse the 2 completed markets and run only the missing 3rd"
    );
    assert_eq!(
        partial_step2.created_runs[0].run_id,
        partial_step1.created_runs[0].run_id
    );
    assert_eq!(
        partial_step2.created_runs[1].run_id,
        partial_step1.created_runs[1].run_id
    );

    // 6. Verify read-only sizing preview (`persist: false`) NEVER bumps `thread.version` (prevents 409 on next prompt!)
    let ver_before_ro = restarted
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p80_s2c")
        .await
        .unwrap()
        .unwrap()
        .version;
    let _ = resolve_comparison_view(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            sizing_request: Some(PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: "shares".to_string(),
                increment: Some(1.0),
                preview_size: Some(29.0),
                include_fees: true,
                account_constraints: standard_accts(Some(1.0), Some(2.0)),
                ..Default::default()
            }),
            is_preview: true,
            persist: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ver_after_ro = restarted
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p80_s2c")
        .await
        .unwrap()
        .unwrap()
        .version;
    assert_eq!(
        ver_before_ro, ver_after_ro,
        "read-only sizing preview must NOT bump thread.version"
    );

    // 7. Expired preview -> MUST reject with conflict/error (0 runs created)
    {
        let pid_1_3 = offer_1_3.preview_id.as_deref().unwrap();
        let mut rec = restarted
            .store
            .get_sizing_preview(DEFAULT_ANALYSIS_OWNER, pid_1_3)
            .await
            .unwrap()
            .expect("durable preview stored in analysis_previews");
        rec.expires_at = Utc::now() - ChronoDuration::minutes(5);
        restarted.store.save_sizing_preview(&rec).await.unwrap();
    }
    let exp_err = execute_multi_market_size_test(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer_1_3.preview_id.clone(),
            preview_digest: offer_1_3.preview_digest.clone(),
            expected_settings_version: offer_1_3.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_3),
            proposed_weights: offer_1_3.proposed_weights.clone(),
            size_label: "Expired test".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_expired".to_string()),
        },
    )
    .await;
    assert!(exp_err.is_err(), "expired preview must be rejected");

    // 7. Edit comparison settings after preview -> bumps settings_version -> MUST return 409 Conflict!
    let _ = resolve_comparison_view(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "update".to_string(),
                rule_id: Some("rebound_upside_cap".to_string()),
                rules: vec![rule_cap(9500.0)],
                expected_settings_version: offer_1_2.settings_version,
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let stale_err = execute_multi_market_size_test(
        &restarted,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id),
            preview_id: offer_1_2.preview_id.clone(),
            preview_digest: offer_1_2.preview_digest.clone(),
            expected_settings_version: offer_1_2.settings_version,
            parent_run_ids: offer_parent_ids(&offer_1_2),
            proposed_weights: offer_1_2.proposed_weights.clone(),
            size_label: "Stale edit test".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_stale_edit".to_string()),
        },
    )
    .await;
    assert!(
        stale_err.is_err(),
        "settings edit after preview must reject stale confirmation"
    );
}

/// Section 2D: HTTP + OAuth 2.1 `/mcp` parity for the Phase 80 headline question,
/// `rerun_analysis(mode="test_size_across_markets")` without `run_id`, and `2026-12-15.phase80.v1` diagnostics!
#[tokio::test]
async fn section2_http_and_oauth_mcp_parity_for_phase80_question() {
    let state = build_state();
    let runs = make_engine_consistent_six_runs(&state, "an_p80_mcp", standard_positions()).await;
    let cmp_id = seed_runs_with_rules(
        &state,
        "an_p80_mcp",
        runs,
        vec![rule_floor(0.0), rule_cap(10_000.0)],
    )
    .await;

    let app = build_router(state.clone());
    let cookie = mint_admin_cookie(&app).await;
    let token = mint_admin_mcp_token(&app).await;

    // 1. Diagnostics catalog & widget version must match authoritative constants (>= phase80.v1)
    let diag = mcp_call(
        &app,
        &token,
        "get_analysis",
        json!({ "action": "diagnostics" }),
    )
    .await;
    let diag_sc = &diag["structuredContent"];
    assert_eq!(diag_sc["catalog_version"], ANALYSIS_CATALOG_VERSION);
    assert_eq!(
        diag_sc["resource_version"],
        ANALYSIS_WIDGET_RESOURCE_VERSION
    );
    assert!(
        ANALYSIS_CATALOG_VERSION >= "2026-12-15.phase80.v1",
        "Expected catalog >= phase80.v1, got {ANALYSIS_CATALOG_VERSION}"
    );
    assert!(
        ANALYSIS_WIDGET_RESOURCE_VERSION >= "2026-12-15.phase80.v1",
        "Expected resource >= phase80.v1, got {ANALYSIS_WIDGET_RESOURCE_VERSION}"
    );

    // 2. Ask the Phase 80 headline question via BOTH HTTP and OAuth MCP with the fee-jump book!
    let jump_accts = json!([
        {
            "account_id": "acct_a",
            "account_label": "Account A",
            "total_shares": 28.0,
            "locked_shares": 0.0,
            "step_shares": 1.0,
            "fee_fixed_reporting": 0.0,
            "unit_price_reporting": 100.0
        },
        {
            "account_id": "acct_b",
            "account_label": "Account B",
            "total_shares": 272.0,
            "locked_shares": 0.0,
            "step_shares": 1.0,
            "fee_fixed_reporting": 35.0,
            "unit_price_reporting": 100.0
        }
    ]);
    let prompt = "Which change gives me the most protection after fees, can my accounts fund it, and what would I own afterward? No new runs.";

    let http_ask_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/ask")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "prompt": prompt,
                        "analysis_id": "an_p80_mcp",
                        "comparison_id": cmp_id,
                        "reporting_currency": "SGD",
                        "sizing_request": {
                            "ticker": "PLTR",
                            "proceeds_ticker": "CASH-USD",
                            "size_unit": "shares",
                            "increment": 1.0,
                            "include_fees": true,
                            "objective": "max_selloff_protection",
                            "account_constraints": jump_accts
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(http_ask_res.status(), StatusCode::OK);
    let http_json: Value = serde_json::from_slice(
        &to_bytes(http_ask_res.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();

    let mcp_ask = mcp_call(
        &app,
        &token,
        "ask_analysis",
        json!({
            "prompt": prompt,
            "analysis_id": "an_p80_mcp",
            "comparison_id": cmp_id,
            "reporting_currency": "SGD",
            "sizing_request": {
                "ticker": "PLTR",
                "proceeds_ticker": "CASH-USD",
                "size_unit": "shares",
                "increment": 1.0,
                "include_fees": true,
                "objective": "max_selloff_protection",
                "account_constraints": jump_accts
            }
        }),
    )
    .await;
    let mcp_sc = &mcp_ask["structuredContent"];
    let http_rec = &http_json["comparison"]["position_sizing"]["recommended_point"];
    let mcp_rec = &mcp_sc["comparison"]["position_sizing"]["recommended_point"];
    assert_eq!(http_rec["size_value"], mcp_rec["size_value"]);
    assert_eq!(
        http_rec["fee_summary"]["total_fee_reporting"],
        mcp_rec["fee_summary"]["total_fee_reporting"]
    );

    // 3. Confirm via OAuth MCP `rerun_analysis(mode="test_size_across_markets")` WITHOUT `run_id`!
    let mcp_offer = &mcp_sc["comparison"]["position_sizing"]["multi_market_test_offer"];
    let mcp_parents: Vec<String> = mcp_offer["child_market_plans"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["parent_run_id"].as_str().map(ToString::to_string))
        .collect();
    let mcp_rerun = mcp_call(
        &app,
        &token,
        "rerun_analysis",
        json!({
            "mode": "test_size_across_markets",
            "comparison_id": cmp_id,
            "preview_id": mcp_offer["preview_id"],
            "preview_digest": mcp_offer["preview_digest"],
            "expected_settings_version": mcp_offer["settings_version"],
            "parent_run_ids": mcp_parents,
            "proposed_weights": mcp_offer["proposed_weights"],
            "size_label": "MCP Phase 80 Confirm",
            "reporting_currency": "SGD",
            "request_id": "req_mcp_p80_confirm"
        }),
    )
    .await;
    let rerun_sc = &mcp_rerun["structuredContent"];
    assert_eq!(rerun_sc["verification_status"], "verified");
    assert_eq!(rerun_sc["created_runs"].as_array().unwrap().len(), 3);
    assert!(rerun_sc["predicted_vs_actual"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["status"] == "verified"));
}
