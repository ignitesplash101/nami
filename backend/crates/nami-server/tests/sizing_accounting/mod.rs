//! Money, share and account arithmetic of the position sizer: a size is offered only when the
//! stated shares, marks, fees and account cash really add up to it.
//!
//! Included from `phase79_exact_preview_and_quantity_sizing.rs` so it shares the synthetic
//! fixtures and helpers.

use super::phase80_regressions::make_engine_consistent_six_runs;
use super::*;
use nami_core::analysis::PositionSizingResult;

fn solve_with_cash(
    opening_cash: f64,
    positions: Vec<PositionRecord>,
    rules: &[ComparisonThresholdRule],
    req: &PositionSizingRequest,
) -> PositionSizingResult {
    let mut runs = make_six_runs_with_opening_cash("an_accounting", opening_cash).to_vec();
    if !positions.is_empty() {
        attach_positions(&mut runs, positions);
    }
    let matrix = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");
    compute_feasible_position_size(&runs, &matrix, rules, req, None, "SGD", "en")
}

fn solve(
    positions: Vec<PositionRecord>,
    rules: &[ComparisonThresholdRule],
    req: &PositionSizingRequest,
) -> PositionSizingResult {
    solve_with_cash(0.0, positions, rules, req)
}

fn pltr(id: &str, shares: f64, mark: f64, account: &str, notes: &str) -> PositionRecord {
    make_share_position(id, "PLTR", shares, Some(mark), account, None, None, notes)
}

fn cash(id: &str, ticker: &str, amount: f64, currency: &str, account: &str) -> PositionRecord {
    PositionRecord {
        asset_class: AssetClass::Cash,
        input_mode: PositionInputMode::MonetaryBalance,
        currency: currency.to_string(),
        manual_price: Some(1.0),
        ..make_share_position(id, ticker, amount, None, account, None, None, "")
    }
}

fn whole_shares(preview: Option<f64>) -> PositionSizingRequest {
    PositionSizingRequest {
        ticker: Some("PLTR".to_string()),
        proceeds_ticker: Some("CASH-USD".to_string()),
        size_unit: "shares".to_string(),
        increment: Some(1.0),
        preview_size: preview,
        ..Default::default()
    }
}

/// A trim may cost upside in the rebound; an add costs money in the sell-offs.
fn rule_selloff_cost(limit: f64) -> ComparisonThresholdRule {
    ComparisonThresholdRule {
        rule_id: "selloff_cost_cap".to_string(),
        market_role: Some("selloff".to_string()),
        ..rule_cap(limit)
    }
}

fn add_shares(preview: f64) -> PositionSizingRequest {
    PositionSizingRequest {
        direction: Some("add".to_string()),
        ..whole_shares(Some(preview))
    }
}

/// The PLTR sleeve is S$30,000 in every fixture run; 300 shares at S$100.005 are S$30,001.50.
#[test]
fn a_mark_that_disagrees_with_the_sleeve_blocks_every_size() {
    let rules = [rule_floor(650.0), rule_cap(350.0)];
    let agreed = solve(
        vec![pltr("p", 300.0, 100.0, "A", "")],
        &rules,
        &whole_shares(Some(29.0)),
    );
    assert!(agreed.selected_preview.as_ref().unwrap().confirmable);

    let ps = solve(
        vec![pltr("p", 300.0, 100.005, "A", "")],
        &rules,
        &whole_shares(Some(29.0)),
    );
    let preview = ps.selected_preview.as_ref().expect("preview");
    assert!(!preview.feasible && !preview.confirmable, "{preview:?}");
    assert!(ps.multi_market_test_offer.is_none());
    assert_eq!(
        (ps.status.as_str(), ps.data_completeness.as_str()),
        ("incomplete", "mark_mismatch")
    );
}

/// The compared example trims 10% of 297 shares: 29.70 shares cannot be sold in whole shares.
#[test]
fn the_compared_example_needs_an_account_split_like_any_other_size() {
    let ps = solve(
        vec![pltr("p", 297.0, 30_000.0 / 297.0, "A", "fee_fixed=40")],
        &[rule_floor(650.0), rule_cap(400.0)],
        &PositionSizingRequest {
            include_fees: true,
            ..whole_shares(None)
        },
    );
    let example = ps.current_example_point.as_ref().expect("example");
    assert!(!example.feasible, "{example:?}");
    assert_ne!(ps.current_example_feasible, Some(true));
}

#[test]
fn a_suggested_limit_is_one_the_book_can_really_meet() {
    // 20 unlocked shares protect about S$455, so no upside allowance can reach the S$650 floor.
    let ps = solve(
        vec![pltr("p", 300.0, 100.0, "A", "locked_shares=280")],
        &[rule_floor(650.0), rule_cap(200.0)],
        &whole_shares(None),
    );
    assert!(ps.discrete_min.is_none());
    assert!(
        ps.relaxation_suggestions
            .iter()
            .all(|s| s.rule_id != "rebound_upside_cap"),
        "{:?}",
        ps.relaxation_suggestions
    );

    // Selling costs S$10: the suggestion has to leave room for the fee under both rules.
    let positions = || vec![pltr("p", 300.0, 100.0, "A", "fee_fixed=10")];
    let after_fees = PositionSizingRequest {
        include_fees: true,
        ..whole_shares(None)
    };
    let ps = solve(
        positions(),
        &[rule_floor(650.0), rule_cap(300.0)],
        &after_fees,
    );
    let suggestion = ps
        .relaxation_suggestions
        .iter()
        .find(|s| s.rule_id == "rebound_upside_cap")
        .expect("a higher upside allowance helps");
    let retried = solve(
        positions(),
        &[
            rule_floor(650.0),
            rule_cap(suggestion.suggested_limit_value),
        ],
        &after_fees,
    );
    assert_eq!(
        retried.discrete_min,
        Some(suggestion.resulting_size_value),
        "{suggestion:?}"
    );
}

#[test]
fn an_add_is_paid_only_from_the_proceeds_cash_of_the_same_account() {
    let rules = [rule_selloff_cost(1_000.0)];
    let book = |usd_in_a: f64| {
        vec![
            pltr("p", 300.0, 100.0, "A", ""),
            cash("a_usd", "CASH-USD", usd_in_a, "SGD", "A"),
            cash("a_jpy", "CASH-JPY", 10_000.0, "SGD", "A"),
            cash("b_usd", "CASH-USD", 5_000.0 - usd_in_a, "SGD", "B"),
        ]
    };
    let funded = solve_with_cash(0.05, book(4_500.0), &rules, &add_shares(40.0));
    assert!(funded.selected_preview.as_ref().unwrap().feasible);

    let short = solve_with_cash(0.05, book(1_000.0), &rules, &add_shares(40.0));
    let preview = short.selected_preview.as_ref().expect("preview");
    assert!(!preview.feasible && !preview.confirmable, "{preview:?}");
}

#[test]
fn lots_of_one_account_share_its_cash_and_pay_one_fee() {
    let rules = [rule_selloff_cost(1_100.0)];
    let book = || {
        vec![
            pltr("lot1", 150.0, 100.0, "A", "fee_fixed=1"),
            pltr("lot2", 150.0, 100.0, "A", "fee_fixed=1"),
            cash("a_usd", "CASH-USD", 2_500.0, "SGD", "A"),
            cash("b_usd", "CASH-USD", 2_500.0, "SGD", "B"),
        ]
    };
    let after_fees = |shares: f64| PositionSizingRequest {
        include_fees: true,
        ..add_shares(shares)
    };
    let ps = solve_with_cash(0.05, book(), &rules, &after_fees(24.0));
    let preview = ps.selected_preview.as_ref().expect("preview");
    assert!(preview.feasible, "{:?}", preview.failed_reasons);
    let fees = preview.fee_summary.as_ref().expect("fees");
    assert!((fees.total_fee_reporting - 1.0).abs() < 1e-9, "{fees:?}");

    let ps = solve_with_cash(0.05, book(), &rules, &after_fees(45.0));
    let preview = ps.selected_preview.as_ref().expect("preview");
    assert!(!preview.feasible && !preview.confirmable, "{preview:?}");
}

#[test]
fn lots_need_a_stated_lot_size() {
    let rules = [rule_floor(600.0), rule_cap(360.0)];
    let in_lots = |lot_size: Option<f64>| {
        solve(
            vec![pltr("p", 300.0, 100.0, "A", "")],
            &rules,
            &PositionSizingRequest {
                size_unit: "lots".to_string(),
                lot_size,
                ..whole_shares(None)
            },
        )
    };
    assert_eq!(in_lots(Some(10.0)).discrete_min, Some(3.0));
    let ps = in_lots(None);
    assert_eq!(ps.status, "incomplete");
    assert!(ps.multi_market_test_offer.is_none() && ps.discrete_min.is_none());
}

#[test]
fn a_retirement_lock_needs_ira_as_a_word_of_its_own() {
    let rules = [rule_floor(650.0), rule_cap(350.0)];
    for (account, sellable) in [("Akira Main", true), ("Roth IRA", false)] {
        let ps = solve(
            vec![pltr("p", 300.0, 100.0, account, "")],
            &rules,
            &PositionSizingRequest {
                locked_accounts: vec!["retirement".to_string()],
                ..whole_shares(Some(29.0))
            },
        );
        let feasible = ps.selected_preview.as_ref().is_some_and(|p| p.feasible);
        assert_eq!(feasible, sellable, "{account}");
    }
}

/// 100,000 shares at S$0.30 traded in lots of 100: the search counts lots, not single shares.
#[test]
fn a_large_book_with_round_lots_is_searched_in_full() {
    let ps = solve(
        vec![pltr("p", 100_000.0, 0.3, "A", "step_shares=100")],
        &[rule_floor(1_300.0)],
        &whole_shares(Some(60_000.0)),
    );
    let preview = ps.selected_preview.as_ref().expect("preview");
    assert!(preview.feasible, "{:?}", preview.failed_reasons);
    assert_eq!(preview.ending_shares, Some(40_000.0));
}

#[test]
fn regret_counts_the_compared_example_as_a_choice() {
    let regret_limit = |limit: f64| ComparisonThresholdRule {
        rule_id: "regret".to_string(),
        label: format!("Regret <= S${limit:.0}"),
        kind: "max_regret".to_string(),
        market_role: None,
        ..rule_cap(limit)
    };
    // Only 15 shares can be sold. The compared 30-share trim protects twice as much, so 15 shares
    // forgo about S$349 in the first sell-off.
    let largest_allowed = |limit: f64| {
        solve(
            vec![pltr("p", 300.0, 100.0, "A", "locked_shares=285")],
            &[rule_floor(300.0), regret_limit(limit)],
            &whole_shares(None),
        )
        .discrete_max
    };
    assert_eq!(largest_allowed(1_000.0), Some(15.0));
    assert_eq!(largest_allowed(340.0), None);
}

#[test]
fn a_rule_bound_to_an_absent_market_is_never_reported_as_met() {
    let runs = make_six_runs("an_accounting").to_vec();
    let evaluate = |rule: ComparisonThresholdRule| {
        let matrix = build_matched_matrix_with_context(
            &runs,
            Some("anrun_a"),
            std::slice::from_ref(&rule),
            &ThresholdEvalContext::default(),
            "SGD",
            "en",
        )
        .expect("matched matrix");
        let ps = compute_feasible_position_size(
            &runs,
            &matrix,
            &[rule],
            &PositionSizingRequest {
                size_unit: "pct_of_holding".to_string(),
                ..whole_shares(None)
            },
            None,
            "SGD",
            "en",
        );
        (matrix, ps)
    };
    let (matrix, _) = evaluate(rule_floor(600.0));
    let first_market = matrix.cols[0].key.clone();
    for bound in [
        ComparisonThresholdRule {
            market_col_keys: vec![first_market.clone(), "removed_market".to_string()],
            ..rule_floor(600.0)
        },
        ComparisonThresholdRule {
            market_run_ids: vec!["anrun_a".to_string(), "removed_run".to_string()],
            ..rule_floor(600.0)
        },
    ] {
        let (matrix, ps) = evaluate(bound);
        let evaluation = matrix.threshold_evaluation.as_ref().unwrap();
        let statuses: Vec<&str> = evaluation
            .checks
            .iter()
            .map(|c| c.status.as_str())
            .collect();
        assert!(statuses.contains(&"not_evaluable"), "{statuses:?}");
        assert_eq!(ps.status, "incomplete");
        assert!(ps.multi_market_test_offer.is_none());
    }
}

/// Seeds six matching runs and previews `req` on their comparison.
async fn preview(
    state: &AppState,
    analysis_id: &str,
    positions: Vec<PositionRecord>,
    req: PositionSizingRequest,
) -> (String, PositionSizingResult) {
    let runs = make_engine_consistent_six_runs(state, analysis_id, positions).await;
    let cmp_id = seed_runs_with_rules(state, analysis_id, runs, vec![rule_floor(1.0)]).await;
    let reply = ask_analysis(
        state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest trim of PLTR? No new runs.".to_string(),
            analysis_id: Some(analysis_id.to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            sizing_request: Some(req),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (cmp_id, *reply.comparison.unwrap().position_sizing.unwrap())
}

#[tokio::test]
async fn a_confirmed_trim_sells_the_unlocked_shares_of_each_lot_once() {
    let state = build_state();
    let positions = vec![
        pltr("pos_pltr_a", 200.0, 100.0, "Account A", "locked_shares=195"),
        pltr("pos_pltr_b", 100.0, 100.0, "Account A", ""),
    ];
    let (cmp_id, sizing) = preview(&state, "an_lots", positions, whole_shares(Some(29.0))).await;
    let offer = sizing.multi_market_test_offer.expect("confirmable offer");
    let outcome = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id),
            preview_id: offer.preview_id.clone(),
            preview_digest: offer.preview_digest.clone(),
            expected_settings_version: offer.settings_version,
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        outcome.verification_status, "verified",
        "{}",
        outcome.verification_summary
    );
    let left = |id: &str| {
        let mut lots = outcome.created_runs[0].resolved_positions.iter();
        lots.find(|p| p.position_id == id).unwrap().quantity
    };
    assert_eq!((left("pos_pltr_a"), left("pos_pltr_b")), (195.0, 76.0));
}

/// 9.666667% has no 0.01% step behind it: the size was typed, not picked from a grid.
#[tokio::test]
async fn an_exact_percentage_stays_confirmable_when_its_preview_is_reopened() {
    let state = build_state();
    let positions = vec![pltr("pos_pltr_a", 300.0, 100.0, "Account A", "")];
    let exact = PositionSizingRequest {
        size_unit: "pct_of_holding".to_string(),
        increment: None,
        ..whole_shares(Some(29.0 / 3.0))
    };
    let (cmp_id, sizing) = preview(&state, "an_exact_pct", positions, exact).await;
    let first = sizing.selected_preview.expect("preview");
    assert!(first.confirmable, "{:?}", first.blocked_reason);

    let reopened = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id),
            preview_id: first.preview_id,
            reporting_currency: Some("SGD".to_string()),
            language: Some("ja".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let again = reopened.position_sizing.unwrap().selected_preview.unwrap();
    assert!(again.confirmable, "{:?}", again.blocked_reason);
}

#[tokio::test]
async fn a_trim_stated_as_a_percentage_respects_locked_shares() {
    let state = build_state();
    let positions = vec![pltr("p", 300.0, 100.0, "Account A", "locked_shares=285")];
    let runs = make_engine_consistent_six_runs(&state, "an_locked_pct", positions).await;
    seed_runs_with_rules(&state, "an_locked_pct", runs, vec![rule_floor(1.0)]).await;
    for (prompt, allowed) in [
        ("Reduce PLTR by 4% of the current holding and keep the proceeds as USD cash as a hypothetical only", true),
        ("Reduce PLTR by 10% of the current holding and keep the proceeds as USD cash as a hypothetical only", false),
        ("Reduce PLTR portfolio weight by 3 percentage points and keep the proceeds as USD cash as a hypothetical only", false),
    ] {
        let reply = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                prompt: prompt.to_string(),
                analysis_id: Some("an_locked_pct".to_string()),
                run_id: Some("anrun_a".to_string()),
                reporting_currency: Some("SGD".to_string()),
                ..Default::default()
            },
        )
        .await;
        match reply {
            Ok(answer) => assert!(allowed, "{prompt}: {}", answer.answer_markdown),
            Err(e) => {
                assert!(!allowed, "{prompt}: {e:?}");
                assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY, "{prompt}: {e:?}");
            }
        }
    }
}
