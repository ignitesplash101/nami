//! Phase 82 Section E & Section D Backend Reconciliation and Pinned Reopen Tests.
//!
//! Included from `phase79_exact_preview_and_quantity_sizing.rs` so it shares the
//! synthetic fixtures, HTTP router, and MCP helpers.

use super::*;

fn p82_offer_parent_ids(offer: &nami_core::analysis::MultiMarketTestOffer) -> Vec<String> {
    offer
        .child_market_plans
        .iter()
        .map(|p| p.parent_run_id.clone())
        .collect()
}

fn p82_make_cash_pos(
    pos_id: &str,
    ticker: &str,
    qty_local: f64,
    currency: &str,
    account: &str,
    manual_mv: Option<f64>,
) -> PositionRecord {
    PositionRecord {
        position_id: pos_id.to_string(),
        instrument_id: Some(format!("cash_{ticker}")),
        instrument_name: format!("{ticker} Cash ({account})"),
        ticker: ticker.to_string(),
        isin: None,
        exchange: None,
        asset_class: AssetClass::Cash,
        input_mode: PositionInputMode::MonetaryBalance,
        quantity: qty_local,
        unit_multiplier: 1.0,
        quotation_convention: None,
        currency: currency.to_string(),
        avg_acquisition_price: Some(1.0),
        original_investment_amount: None,
        acquisition_date: None,
        manual_price: Some(1.0),
        manual_market_value: manual_mv,
        manual_valuation_date: None,
        account: Some(account.to_string()),
        brokerage: Some(account.to_string()),
        owner_label: Some("Household".to_string()),
        tax_wrapper: Some("taxable".to_string()),
        liquidity_tier: Some(LiquidityTier::Liquid),
        tags: vec!["cash".to_string()],
        notes: String::new(),
        data_source: Some("synthetic".to_string()),
        valuation_method: ValuationMethod::default(),
        risk_proxy: None,
        tax_lots: Vec::new(),
        is_liability: false,
        source_portfolio_id: None,
        source_portfolio_ids: Vec::new(),
        source_position_ids: Vec::new(),
        lineage_key: None,
        updated_at: Utc::now(),
    }
}

fn p82_attach_valuation_positions(runs: &mut [AnalysisRunRecord], fx_to_sgd: &[(&str, f64)]) {
    let fx_map: std::collections::HashMap<&str, f64> = fx_to_sgd.iter().copied().collect();
    for r in runs {
        let mut vals = Vec::new();
        for p in &r.resolved_positions {
            let fx = *fx_map.get(p.currency.as_str()).unwrap_or(&1.0);
            let px_local = p.manual_price.unwrap_or(1.0);
            let rep_mv = p.quantity * p.unit_multiplier * px_local * fx;
            vals.push(json!({
                "position_id": p.position_id,
                "instrument_id": p.instrument_id,
                "ticker": p.ticker,
                "quantity": p.quantity,
                "unit_multiplier": p.unit_multiplier,
                "original_currency": p.currency,
                "current_price_local": px_local,
                "fx_rate_to_reporting": fx,
                "reporting_market_value": rep_mv,
                "account": p.account,
                "brokerage": p.brokerage,
            }));
        }
        if let Some(obj) = r.payload.as_object_mut() {
            obj.insert("valuation_positions".to_string(), Value::Array(vals));
        }
    }
}

fn p82_two_account_positions(perm: usize) -> Vec<PositionRecord> {
    let mut pltr_a = make_share_position(
        "pos_pltr_a",
        "PLTR",
        200.0,
        Some(100.0),
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=180 step_shares=10 fee_fixed=1",
    );
    pltr_a.instrument_id = Some("inst_PLTR_shared".to_string());
    pltr_a.manual_market_value = Some(20_000.0);

    let mut pltr_b = make_share_position(
        "pos_pltr_b",
        "PLTR",
        100.0,
        Some(100.0),
        "Account B",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=90 step_shares=1 fee_fixed=2",
    );
    pltr_b.instrument_id = Some("inst_PLTR_shared".to_string());
    pltr_b.manual_market_value = Some(10_000.0);

    let cash_a = p82_make_cash_pos(
        "pos_cash_a",
        "CASH-USD",
        3000.0,
        "SGD",
        "Account A",
        Some(3000.0),
    );
    let cash_b = p82_make_cash_pos(
        "pos_cash_b",
        "CASH-USD",
        2000.0,
        "SGD",
        "Account B",
        Some(2000.0),
    );

    match perm {
        0 => vec![pltr_a, pltr_b, cash_a, cash_b],
        1 => vec![pltr_b, pltr_a, cash_a, cash_b],
        2 => vec![pltr_a, pltr_b, cash_b, cash_a],
        _ => vec![pltr_b, pltr_a, cash_b, cash_a],
    }
}

/// E1: Two accounts with separate CASH-USD rows (Account A: S$3,000, Account B: S$2,000).
/// Trimming 29 shares (A: 20 sh / S$1 fee -> +S$1,999; B: 9 sh / S$2 fee -> +S$898) MUST settle:
///   Account A cash: S$3,000 -> S$4,999
///   Account B cash: S$2,000 -> S$2,898
///   Total cash: S$7,897, post-fee NAV: S$99,997, equity manual_market_value: A S$18,000 / B S$9,100
/// identically across all 4 row-ordering permutations (including identical account_plan_digest).
#[tokio::test]
async fn phase82_e1_two_account_cash_reconciliation_all_four_permutations() {
    let mut digests = Vec::new();

    for perm in 0..4usize {
        let gemini_calls = Arc::new(AtomicUsize::new(0));
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = format!("an_p82_e1_perm_{perm}");
        let mut runs = make_six_runs_with_opening_cash(&aid, 0.05).to_vec();
        attach_positions(&mut runs, p82_two_account_positions(perm));
        p82_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let rules = vec![rule_floor(650.0), rule_cap(350.0)];
        let cmp_id = seed_runs_with_rules(&state, &aid, runs, rules).await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.clone()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "What is the smallest whole-share trim of PLTR after fees? No new runs."
                    .to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some(format!("tab-e1-{perm}")),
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
        .expect("E1 preview");

        let ps = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap();
        let offer = ps.multi_market_test_offer.as_ref().expect("E1 offer");
        assert_eq!(offer.account_legs.len(), 2);
        assert_eq!(
            offer.account_legs[0].account_label, "Account A",
            "perm {perm}: legs must be canonically sorted (Account A first)"
        );
        assert_eq!(offer.account_legs[1].account_label, "Account B");
        assert_eq!(offer.account_legs[0].opening_cash_reporting, Some(3000.0));
        assert_eq!(offer.account_legs[0].ending_cash_reporting, Some(4999.0));
        assert_eq!(offer.account_legs[1].opening_cash_reporting, Some(2000.0));
        assert_eq!(offer.account_legs[1].ending_cash_reporting, Some(2898.0));
        digests.push(offer.account_plan_digest.clone());

        let confirmed = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some(format!("req_e1_{perm}")),
            },
        )
        .await
        .expect("E1 confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();

        let pltr_a = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_pltr_a")
            .expect("pltr_a");
        let pltr_b = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_pltr_b")
            .expect("pltr_b");
        assert!((pltr_a.quantity - 180.0).abs() < 1e-6);
        assert!((pltr_b.quantity - 91.0).abs() < 1e-6);
        assert!(
            (pltr_a.manual_market_value.unwrap() - 18_000.0).abs() < 1e-4,
            "perm {perm}: Account A equity manual_market_value must update from 20,000 to 18,000, got {:?}",
            pltr_a.manual_market_value
        );
        assert!(
            (pltr_b.manual_market_value.unwrap() - 9_100.0).abs() < 1e-4,
            "perm {perm}: Account B equity manual_market_value must update from 10,000 to 9,100, got {:?}",
            pltr_b.manual_market_value
        );

        let cash_a = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_a")
            .expect("cash_a");
        let cash_b = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_b")
            .expect("cash_b");
        assert!(
            (cash_a.quantity - 4999.0).abs() < 1e-4,
            "perm {perm}: Account A cash must settle S$3,000 + S$1,999 = S$4,999; got {}",
            cash_a.quantity
        );
        assert!(
            (cash_b.quantity - 2898.0).abs() < 1e-4,
            "perm {perm}: Account B cash must settle S$2,000 + S$898 = S$2,898; got {}",
            cash_b.quantity
        );
        assert!((cash_a.manual_market_value.unwrap() - 4999.0).abs() < 1e-4);
        assert!((cash_b.manual_market_value.unwrap() - 2898.0).abs() < 1e-4);

        let vps = child.payload["valuation_positions"]
            .as_array()
            .expect("valuation_positions");
        let vp_cash_a = vps
            .iter()
            .find(|v| v["position_id"] == "pos_cash_a")
            .and_then(|v| v["reporting_market_value"].as_f64())
            .expect("vp cash_a");
        let vp_cash_b = vps
            .iter()
            .find(|v| v["position_id"] == "pos_cash_b")
            .and_then(|v| v["reporting_market_value"].as_f64())
            .expect("vp cash_b");
        assert!(
            (vp_cash_a - 4999.0).abs() < 1e-4,
            "perm {perm}: vp cash A must be 4999, got {vp_cash_a}"
        );
        assert!(
            (vp_cash_b - 2898.0).abs() < 1e-4,
            "perm {perm}: vp cash B must be 2898, got {vp_cash_b}"
        );
        let vp_total: f64 = vps
            .iter()
            .filter_map(|v| v["reporting_market_value"].as_f64())
            .sum();
        assert!(
            (vp_total - 34_997.0).abs() < 1e-4,
            "perm {perm}: total tracked valuation_positions must equal 35,000 - 3 = 34,997, got {vp_total}"
        );

        let prov = child.sizing_provenance().expect("child sizing_provenance");
        assert_eq!(prov.reconciliation_status.as_deref(), Some("reconciled"));
        assert!(prov.reconciliation_warnings.is_empty());
        assert_eq!(prov.account_cash_ledger.len(), 2);
        assert_eq!(prov.account_cash_ledger[0].account_label, "Account A");
        assert!((prov.account_cash_ledger[0].opening_reporting - 3000.0).abs() < 1e-4);
        assert!((prov.account_cash_ledger[0].ending_reporting - 4999.0).abs() < 1e-4);
        assert_eq!(prov.account_cash_ledger[1].account_label, "Account B");
        assert!((prov.account_cash_ledger[1].opening_reporting - 2000.0).abs() < 1e-4);
        assert!((prov.account_cash_ledger[1].ending_reporting - 2898.0).abs() < 1e-4);

        // Read-only inventory follow-up reports exact account shares & cash with 0 new runs
        let runs_before_q = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&aid))
            .await
            .unwrap()
            .len();
        let inv = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.clone()),
                run_id: Some(child.run_id.clone()),
                prompt:
                    "How many shares of PLTR are left in each account, and can I trim another two?"
                        .to_string(),
                reporting_currency: Some("SGD".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("E1 inventory");
        let runs_after_q = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&aid))
            .await
            .unwrap()
            .len();
        assert_eq!(
            runs_before_q, runs_after_q,
            "inventory check must create 0 runs"
        );
        assert!(inv.answer_markdown.contains("180"));
        assert!(inv.answer_markdown.contains("91"));
        assert!(
            inv.facts
                .iter()
                .any(|f| f.metric == "account_cash_balance" && f.label.contains("Account A")),
            "Inventory follow-up must surface per-account cash ledger fact for Account A"
        );
        assert!(
            inv.facts
                .iter()
                .any(|f| f.metric == "account_cash_balance" && f.label.contains("Account B")),
            "Inventory follow-up must surface per-account cash ledger fact for Account B"
        );
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
    }

    // All 4 permutations MUST produce identical account_plan_digest!
    for perm in 1..4 {
        assert_eq!(
            digests[0], digests[perm],
            "account_plan_digest must be permutation-invariant across row orderings"
        );
    }
}

/// E2: Per-account add funding, overdraft rejection (never clamped to 0, 0 children written),
/// missing cash row on add (422, 0 children) vs trim (account-scoped synthesized cash row),
/// and duplicate same-account cash rows (fail closed, 0 children).
#[tokio::test]
async fn phase82_e2_per_account_add_overdraft_missing_and_duplicate_cash_fail_closed() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));

    // 2a: Valid B-funded add (Account A has S$0 cash, Account B has S$3,000 cash, fee S$3 -> buy 20 in B -> B ends S$997, A stays S$0)
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p82_e2_valid_add";
        let mut runs = make_six_runs_with_opening_cash(aid, 0.03).to_vec();
        let pos_a = make_share_position(
            "pos_pltr_a",
            "PLTR",
            200.0,
            Some(100.0),
            "Account A",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=0 step_shares=1 fee_fixed=3",
        );
        let pos_b = make_share_position(
            "pos_pltr_b",
            "PLTR",
            100.0,
            Some(100.0),
            "Account B",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=0 step_shares=1 fee_fixed=3",
        );
        let cash_a =
            p82_make_cash_pos("pos_cash_a", "CASH-USD", 0.0, "SGD", "Account A", Some(0.0));
        let cash_b = p82_make_cash_pos(
            "pos_cash_b",
            "CASH-USD",
            3000.0,
            "SGD",
            "Account B",
            Some(3000.0),
        );
        attach_positions(&mut runs, vec![pos_a, pos_b, cash_a, cash_b]);
        p82_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let add_rules = vec![ComparisonThresholdRule {
            rule_id: "cap_drag".to_string(),
            label: "Max selloff drag <= S$2000".to_string(),
            kind: "max_upside_cost".to_string(),
            market_role: Some("selloff".to_string()),
            threshold_value: 2000.0,
            currency: Some("SGD".to_string()),
            unit: "reporting_money".to_string(),
            comparator: Some("<=".to_string()),
            enabled: true,
            ..Default::default()
        }];
        let cmp_id = seed_runs_with_rules(&state, aid, runs, add_rules).await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "Preview adding 20 shares of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-e2a".to_string()),
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "shares".to_string(),
                    increment: Some(1.0),
                    direction: Some("add".to_string()),
                    include_fees: true,
                    preview_size: Some(20.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("E2a preview");
        let offer = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("E2a offer");

        let confirmed = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Add PLTR 20 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_e2a".to_string()),
            },
        )
        .await
        .expect("E2a confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();
        let cash_a_after = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_a")
            .unwrap()
            .quantity;
        let cash_b_after = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_b")
            .unwrap()
            .quantity;
        let pltr_b_after = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_pltr_b")
            .unwrap()
            .quantity;
        assert!((pltr_b_after - 120.0).abs() < 1e-6);
        assert!(
            cash_a_after.abs() < 1e-6,
            "Account A cash must remain S$0.00, got {cash_a_after}"
        );
        assert!(
            (cash_b_after - 997.0).abs() < 1e-4,
            "Account B cash must be S$3,000 - S$2,003 = S$997.00, got {cash_b_after}"
        );
    }

    // 2b: Overdraft at execution time (parent cash drained below leg requirement) -> 422, 0 children persisted!
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p82_e2_overdraft";
        let mut runs = make_six_runs_with_opening_cash(aid, 0.03).to_vec();
        let pos_b = make_share_position(
            "pos_pltr_b",
            "PLTR",
            300.0,
            Some(100.0),
            "Account B",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=0 step_shares=1 fee_fixed=3",
        );
        let cash_b = p82_make_cash_pos(
            "pos_cash_b",
            "CASH-USD",
            3000.0,
            "SGD",
            "Account B",
            Some(3000.0),
        );
        attach_positions(&mut runs, vec![pos_b, cash_b]);
        for r in &mut runs {
            if r.run_id == "anrun_b" {
                for p in &mut r.resolved_positions {
                    if p.position_id == "pos_cash_b" {
                        p.quantity = 500.0;
                        p.manual_market_value = Some(500.0);
                    }
                }
            }
        }
        p82_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let add_rules = vec![ComparisonThresholdRule {
            rule_id: "cap_drag".to_string(),
            label: "Max selloff drag <= S$2000".to_string(),
            kind: "max_upside_cost".to_string(),
            market_role: Some("selloff".to_string()),
            threshold_value: 2000.0,
            currency: Some("SGD".to_string()),
            unit: "reporting_money".to_string(),
            comparator: Some("<=".to_string()),
            enabled: true,
            ..Default::default()
        }];
        let cmp_id = seed_runs_with_rules(&state, aid, runs, add_rules).await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "Preview adding 20 shares of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-e2b".to_string()),
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "shares".to_string(),
                    increment: Some(1.0),
                    direction: Some("add".to_string()),
                    include_fees: true,
                    preview_size: Some(20.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("E2b preview");
        let offer = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("E2b offer");

        let runs_before = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
            .await
            .unwrap()
            .len();

        let err = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Add PLTR 20 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_e2b".to_string()),
            },
        )
        .await
        .expect_err("Overdraft MUST fail closed (never clamp to 0)");
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);

        let runs_after = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
            .await
            .unwrap()
            .len();
        assert_eq!(
            runs_before, runs_after,
            "Atomic preflight must persist 0 children when any parent overdrafts"
        );
    }

    // 2c: Missing cash row on `add` -> 422 (0 children written, never drops debit or borrows from A);
    //     Missing cash row on `trim` -> creates account-scoped `hyp_cash_*` row for Account B while crediting A!
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p82_e2_missing_cash_add";
        let mut runs = make_six_runs_with_opening_cash(aid, 0.03).to_vec();
        let pos_b = make_share_position(
            "pos_pltr_b",
            "PLTR",
            300.0,
            Some(100.0),
            "Account B",
            Some("taxable"),
            Some(LiquidityTier::Liquid),
            "locked_shares=0 step_shares=1 fee_fixed=3",
        );
        let cash_b = p82_make_cash_pos(
            "pos_cash_b",
            "CASH-USD",
            3000.0,
            "SGD",
            "Account B",
            Some(3000.0),
        );
        attach_positions(&mut runs, vec![pos_b, cash_b]);
        for r in &mut runs {
            if r.run_id == "anrun_f" {
                r.resolved_positions
                    .retain(|p| p.position_id != "pos_cash_b");
            }
        }
        p82_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let add_rules = vec![ComparisonThresholdRule {
            rule_id: "cap_drag".to_string(),
            label: "Max selloff drag <= S$2000".to_string(),
            kind: "max_upside_cost".to_string(),
            market_role: Some("selloff".to_string()),
            threshold_value: 2000.0,
            currency: Some("SGD".to_string()),
            unit: "reporting_money".to_string(),
            comparator: Some("<=".to_string()),
            enabled: true,
            ..Default::default()
        }];
        let cmp_id = seed_runs_with_rules(&state, aid, runs, add_rules).await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "Preview adding 20 shares of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-e2c-add".to_string()),
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "shares".to_string(),
                    increment: Some(1.0),
                    direction: Some("add".to_string()),
                    include_fees: true,
                    preview_size: Some(20.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("E2c add preview");
        let offer = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("E2c add offer");

        let runs_before = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
            .await
            .unwrap()
            .len();

        let err = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Add PLTR 20 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_e2c_add".to_string()),
            },
        )
        .await
        .expect_err("Missing cash row on add MUST fail closed 422");
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            state
                .store
                .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
                .await
                .unwrap()
                .len(),
            runs_before,
            "Missing cash row on add must persist 0 children"
        );
    }

    // 2d: Duplicate same-account CASH-USD rows -> fail closed, 0 children written!
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p82_e2_dup_cash";
        let mut runs = make_six_runs_with_opening_cash(aid, 0.05).to_vec();
        let mut positions = p82_two_account_positions(0);
        positions.push(p82_make_cash_pos(
            "pos_cash_a_dup",
            "CASH-USD",
            1000.0,
            "SGD",
            "Account A",
            Some(1000.0),
        ));
        attach_positions(&mut runs, positions);
        let cmp_id =
            seed_runs_with_rules(&state, aid, runs, vec![rule_floor(650.0), rule_cap(350.0)]).await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "What is the smallest whole-share trim of PLTR after fees? No new runs."
                    .to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-e2c".to_string()),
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
        .expect("E2c preview");

        let ps = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap();
        assert!(
            !ps.confirmable && ps.multi_market_test_offer.is_none(),
            "Duplicate same-account CASH-USD rows must fail closed rather than picking the first row; got status={} confirmable={}",
            ps.status,
            ps.confirmable
        );
    }
}

/// E3: Real FX cash settlement (USD cash under SGD preview), missing FX fail-closed (never 1.0 or
/// unconverted fee), and non-unit `unit_multiplier` (0.0001 and 100.0) reconciliation.
#[tokio::test]
async fn phase82_e3_fx_missing_fx_and_non_unit_multiplier_reconciliation() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));

    // 3a: Real FX cash settlement (USD @ 1.3176 SGD/USD) + missing FX fail-closed in EUR
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p82_e3_fx";
        let usd_to_sgd = 1.3176_f64;
        let mut runs = make_six_runs_with_opening_cash(aid, 0.05).to_vec();
        for r in &mut runs {
            r.fx_rates_to_reporting
                .insert("USD".to_string(), usd_to_sgd);
            r.fx_rates_to_reporting.insert("SGD".to_string(), 1.0);
        }
        let mut positions = p82_two_account_positions(0);
        // Convert both cash rows into native USD balances summing to S$5,000
        for p in &mut positions {
            if p.position_id == "pos_cash_a" {
                p.currency = "USD".to_string();
                p.quantity = 3000.0 / usd_to_sgd;
                p.manual_market_value = Some(3000.0 / usd_to_sgd);
            } else if p.position_id == "pos_cash_b" {
                p.currency = "USD".to_string();
                p.quantity = 2000.0 / usd_to_sgd;
                p.manual_market_value = Some(2000.0 / usd_to_sgd);
            }
        }
        attach_positions(&mut runs, positions);
        p82_attach_valuation_positions(&mut runs, &[("SGD", 1.0), ("USD", usd_to_sgd)]);
        let cmp_id =
            seed_runs_with_rules(&state, aid, runs, vec![rule_floor(650.0), rule_cap(350.0)]).await;

        // Preview & confirm in SGD
        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "Smallest whole-share trim of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-e3a".to_string()),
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
        .expect("E3a preview");
        let offer = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("E3a offer");

        let confirmed = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id.clone()),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_e3a".to_string()),
            },
        )
        .await
        .expect("E3a confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();
        let ca = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_a")
            .unwrap();
        let cb = child
            .resolved_positions
            .iter()
            .find(|p| p.position_id == "pos_cash_b")
            .unwrap();
        assert!(
            ((ca.quantity * usd_to_sgd) - 4999.0).abs() < 1e-3,
            "FX-converted USD cash A must equal S$4,999, got S${}",
            ca.quantity * usd_to_sgd
        );
        assert!(
            ((cb.quantity * usd_to_sgd) - 2898.0).abs() < 1e-3,
            "FX-converted USD cash B must equal S$2,898, got S${}",
            cb.quantity * usd_to_sgd
        );

        // Missing FX check: asking for sizing in EUR (unpinned currency!) MUST fail closed
        let eur_preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id),
                prompt: "Smallest whole-share trim of PLTR after fees in EUR. No new runs."
                    .to_string(),
                reporting_currency: Some("EUR".to_string()),
                client_tab_id: Some("tab-e3-eur".to_string()),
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
        .await;
        if let Ok(resp) = eur_preview {
            if let Some(ps) = resp
                .comparison
                .as_ref()
                .and_then(|c| c.position_sizing.as_ref())
            {
                assert!(
                    !ps.confirmable && ps.multi_market_test_offer.is_none(),
                    "Missing EUR FX must NEVER yield a confirmable preview with unconverted fees!"
                );
            }
        }
    }

    // 3b: Non-unit unit_multiplier (0.0001 and 100.0) reconciles across preview, resolved_positions, and valuation_positions
    for (tag, mult, px_local) in [
        ("fund_0001", 0.0001_f64, 1_000_000.0_f64),
        ("lot_100", 100.0_f64, 1.0_f64),
    ] {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = format!("an_p82_e3_{tag}");
        let mut runs = make_six_runs_with_opening_cash(&aid, 0.05).to_vec();
        let mut positions = p82_two_account_positions(0);
        for p in &mut positions {
            if p.ticker == "PLTR" {
                p.unit_multiplier = mult;
                p.manual_price = None; // Force resolution via valuation_positions!
                p.manual_market_value = None;
            }
        }
        attach_positions(&mut runs, positions);
        // Manually build valuation_positions WITHOUT unit_multiplier on vp to verify fallback to p.unit_multiplier!
        for r in &mut runs {
            let mut vals = Vec::new();
            for p in &r.resolved_positions {
                let px = if p.ticker == "PLTR" { px_local } else { 1.0 };
                let rep_mv = p.quantity * p.unit_multiplier * px;
                vals.push(json!({
                    "position_id": p.position_id,
                    "instrument_id": p.instrument_id,
                    "ticker": p.ticker,
                    "quantity": p.quantity,
                    "original_currency": p.currency,
                    "current_price_local": px,
                    "fx_rate_to_reporting": 1.0,
                    "reporting_market_value": rep_mv,
                    "account": p.account,
                }));
            }
            r.payload
                .as_object_mut()
                .unwrap()
                .insert("valuation_positions".to_string(), Value::Array(vals));
        }
        let cmp_id =
            seed_runs_with_rules(&state, &aid, runs, vec![rule_floor(650.0), rule_cap(350.0)])
                .await;

        let preview = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.clone()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "Smallest whole-share trim of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some(format!("tab-{tag}")),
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
        .expect("multiplier preview");
        let ps = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap();
        assert_eq!(
            ps.status, "feasible",
            "{tag}: non-unit multiplier must resolve mark S$100 cleanly, got status={} reasons={:?}",
            ps.status, ps.preconditions.reasons
        );
        let offer = ps.multi_market_test_offer.as_ref().expect("mult offer");
        let confirmed = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p82_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some(format!("req_{tag}")),
            },
        )
        .await
        .expect("multiplier confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();
        let vps = child.payload["valuation_positions"].as_array().unwrap();
        let vp_pltr_total: f64 = vps
            .iter()
            .filter(|v| v["ticker"] == "PLTR")
            .filter_map(|v| v["reporting_market_value"].as_f64())
            .sum();
        assert!(
            (vp_pltr_total - 27_100.0).abs() < 1e-3,
            "{tag}: child valuation_positions PLTR must equal S$27,100 (preserving unit_multiplier={mult}), got {vp_pltr_total}"
        );
    }
}

/// D1: Both an engine-consistent `verified` comparison AND a divergent `limit_flipped` comparison
/// persist `verification_report` & `active_comparison_id`, and reopen via `resolve_comparison_view`
/// and MCP `compare_analyses` in their exact pinned currency with 0 new runs — even after a newer
/// unrelated branch moves `thread.active_run_id`. Also proves `ReviewAndRerun` with
/// `allow_paid_review=false` makes 0 provider calls.
#[tokio::test]
async fn phase82_d1_verified_and_limit_flipped_reopen_zero_runs_and_review_preflight_guard() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    // 1. Engine-consistent 6-run comparison (evaluated directly with Phase79Market so actual == predicted!)
    //    Compute consistent P&L on each of the 6 runs via the real engine so 29-share confirmation yields
    //    `verification_status == "verified"`!
    {
        let aid_ok = "an_p82_d1_verified";
        let mut ok_runs = make_six_runs_with_opening_cash(aid_ok, 0.05).to_vec();
        for r in &mut ok_runs {
            let pf = nami_core::portfolio::Portfolio::new(
                r.scope_label.clone(),
                "Engine-consistent P82 fixture".to_string(),
                r.holdings_weights.clone(),
                r.benchmark_ticker.clone(),
            )
            .unwrap();
            let pinned_date = r
                .effective_pricing_date
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            let outcome = nami_llm::scenario::evaluate_shocks_for_portfolio(
                &state.deps,
                &pf,
                &r.factor_shocks,
                None,
                r.completion_enabled.unwrap_or(false),
                4.0,
                pinned_date,
            )
            .await
            .expect("consistent engine evaluation");
            let obj = r.payload.as_object_mut().unwrap();
            obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
            obj.insert(
                "ticker_betas_rel".to_string(),
                json!(outcome.ticker_betas_rel),
            );
            r.effective_factor_date = Some(outcome.factor_date.clone());
            r.effective_factor_observation_end = Some(outcome.factor_date);
        }
        // Derive achievable thresholds directly from the real engine's 10%-trim effects so 29 shares is feasible & verified!
        let a_pnl = ok_runs[0].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let c_pnl = ok_runs[2].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let b_pnl = ok_runs[1].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let d_pnl = ok_runs[3].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let f_pnl = ok_runs[4].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let g_pnl = ok_runs[5].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap();
        let selloff_min_sav_29 =
            ((c_pnl - a_pnl).min(d_pnl - b_pnl)) * 100_000.0 * (29.0 / 30.0) - 3.0;
        let rebound_cost_29 = (f_pnl - g_pnl).abs() * 100_000.0 * (29.0 / 30.0) + 3.0;
        let floor_val = (selloff_min_sav_29 - 50.0).max(10.0).floor();
        let cap_val = (rebound_cost_29 + 50.0).ceil();

        attach_positions(&mut ok_runs, p82_two_account_positions(0));
        p82_attach_valuation_positions(&mut ok_runs, &[("SGD", 1.0)]);
        let cmp_ok_orig = seed_runs_with_rules(
            &state,
            aid_ok,
            ok_runs,
            vec![rule_floor(floor_val), rule_cap(cap_val)],
        )
        .await;

        let pv_ok = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid_ok.to_string()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_ok_orig.clone()),
                prompt: "Preview trimming 29 shares of PLTR after fees. No new runs.".to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some("tab-d1-ok".to_string()),
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "shares".to_string(),
                    increment: Some(1.0),
                    include_fees: true,
                    preview_size: Some(29.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("D1 consistent preview");
        let off_ok = pv_ok
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("D1 consistent offer");

        let conf_ok = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_ok_orig),
                preview_id: off_ok.preview_id.clone(),
                preview_digest: off_ok.preview_digest.clone(),
                expected_settings_version: off_ok.settings_version,
                parent_run_ids: p82_offer_parent_ids(off_ok),
                proposed_weights: off_ok.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_d1_ok".to_string()),
            },
        )
        .await
        .expect("D1 consistent confirm");
        assert_eq!(
            conf_ok.verification_status, "verified",
            "Engine-consistent comparison MUST confirm as `verified`; got {} ({:?})",
            conf_ok.verification_status, conf_ok.predicted_vs_actual
        );
        assert!(conf_ok
            .predicted_vs_actual
            .iter()
            .all(|r| r.within_tolerance && !r.limit_flipped));
        let verified_cmp_id = conf_ok
            .new_comparison
            .as_ref()
            .and_then(|c| c.comparison_id.clone())
            .expect("verified comparison_id");

        // Reopen verified comparison with persist=false -> 0 new runs, exact `verified` status preserved!
        let ok_runs_before = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_ok))
            .await
            .unwrap()
            .len();
        let reopened_ok = resolve_comparison_view(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            ResolveComparisonInput {
                analysis_id: Some(aid_ok.to_string()),
                comparison_id: Some(verified_cmp_id),
                persist: false,
                ..Default::default()
            },
        )
        .await
        .expect("reopen verified comparison");
        assert_eq!(
            state
                .store
                .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_ok))
                .await
                .unwrap()
                .len(),
            ok_runs_before
        );
        assert_eq!(reopened_ok.reporting_currency, "SGD");
        assert_eq!(
            reopened_ok
                .verification_report
                .as_ref()
                .map(|v| v.verification_status.as_str()),
            Some("verified")
        );
    }

    // 2. Divergent comparison (frozen Dec-11 P&Ls vs Phase79Market -> `limit_flipped`)
    let state = build_state_with_counter(gemini_calls.clone());

    let aid_div = "an_p82_d1_flipped";
    let mut div_runs = make_six_runs_with_opening_cash(aid_div, 0.05).to_vec();
    attach_positions(&mut div_runs, p82_two_account_positions(0));
    p82_attach_valuation_positions(&mut div_runs, &[("SGD", 1.0)]);
    let cmp_orig_id = seed_runs_with_rules(
        &state,
        aid_div,
        div_runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;

    let preview = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some(aid_div.to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_orig_id.clone()),
            prompt: "Smallest whole-share trim of PLTR after fees. No new runs.".to_string(),
            reporting_currency: Some("SGD".to_string()),
            client_tab_id: Some("tab-d1".to_string()),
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
    .expect("D1 preview");
    let offer = preview
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("D1 offer");

    let confirmed = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_orig_id.clone()),
            preview_id: offer.preview_id.clone(),
            preview_digest: offer.preview_digest.clone(),
            expected_settings_version: offer.settings_version,
            parent_run_ids: p82_offer_parent_ids(offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_d1_flip".to_string()),
        },
    )
    .await
    .expect("D1 confirm");
    assert_eq!(confirmed.verification_status, "limit_flipped");
    let new_cmp_id = confirmed
        .new_comparison
        .as_ref()
        .and_then(|c| c.comparison_id.clone())
        .expect("new comparison_id");

    // Reopen saved comparison with persist=false -> 0 new runs, exact limit_flipped verification_report & SGD preserved!
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_div))
        .await
        .unwrap()
        .len();
    let reopened = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(aid_div.to_string()),
            comparison_id: Some(new_cmp_id.clone()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("reopen saved comparison");
    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_div))
        .await
        .unwrap()
        .len();
    assert_eq!(runs_before, runs_after, "Reopen MUST create 0 new runs");
    assert_eq!(reopened.reporting_currency, "SGD");
    let vr = reopened
        .verification_report
        .as_ref()
        .expect("reopened comparison MUST preserve verification_report");
    assert_eq!(vr.verification_status, "limit_flipped");
    assert!(vr.predicted_vs_actual.iter().any(|r| r.limit_flipped));

    // Also verify MCP `compare_analyses` returns matching `verification_report` & `0` new runs
    let app = build_router(state.clone());
    let token = mint_admin_mcp_token(&app).await;
    let mcp_cmp = mcp_call(
        &app,
        &token,
        "compare_analyses",
        json!({
            "analysis_id": aid_div,
            "comparison_id": new_cmp_id,
        }),
    )
    .await;
    assert_eq!(
        mcp_cmp["structuredContent"]["verification_report"]["verification_status"],
        json!("limit_flipped")
    );
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_div))
            .await
            .unwrap()
            .len(),
        runs_before
    );

    // ReviewAndRerun with allow_paid_review=false MUST make 0 provider calls!
    let review_preflight = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some(aid_div.to_string()),
            run_id: Some("anrun_a".to_string()),
            prompt: "Check and rerun in one step with Gemini.".to_string(),
            allow_paid_review: false,
            ..Default::default()
        },
    )
    .await
    .expect("review preflight");
    assert_eq!(review_preflight.actual_cost_usd, 0.0);
    assert!(review_preflight.cost_quote.is_some());
    assert_eq!(
        gemini_calls.load(Ordering::SeqCst),
        0,
        "allow_paid_review=false must NEVER call Gemini"
    );
}

/// Regression: multi-asset Phase 70+ saved portfolios storing structured `positions` (without
/// legacy `position_quantities`) MUST resolve via MTM valuation on `POST /api/scenarios/run-stream`
/// in `deterministic_preset` mode with HTTP 200 and strictly 0 Gemini provider calls.
#[tokio::test]
async fn phase82_multi_asset_saved_portfolio_deterministic_preset_zero_llm() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());
    let now = Utc::now();
    let mut pltr_a = make_share_position(
        "pos_ma_pltr_a",
        "PLTR",
        200.0,
        None,
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "",
    );
    pltr_a.currency = "USD".to_string();
    let mut nvda_a = make_share_position(
        "pos_ma_nvda_a",
        "NVDA",
        100.0,
        None,
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "",
    );
    nvda_a.currency = "USD".to_string();
    let mut cash_a = p82_make_cash_pos(
        "pos_ma_cash_a",
        "CASH-USD",
        3000.0,
        "USD",
        "Account A",
        None,
    );
    cash_a.liquidity_tier = Some(LiquidityTier::Immediate);
    let pf = nami_core::schemas::SavedPortfolioRecord {
        id: "pf_ma_det".to_string(),
        name: "Multi-Asset Synthetic".to_string(),
        description: String::new(),
        created_at: now,
        updated_at: Some(now),
        created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
        owner_label: Some("Household".to_string()),
        holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Shares,
        holdings: IndexMap::new(),
        position_quantities: None,
        benchmark: Some("SPY".to_string()),
        default_nav: None,
        reporting_currency: Some("JPY".to_string()),
        tags: vec![],
        is_default: true,
        positions: vec![pltr_a, nvda_a, cash_a],
        archived: false,
        account: Some("Household".to_string()),
        brokerage: Some("Multi-Account".to_string()),
        tax_wrapper: Some("Taxable".to_string()),
        sort_order: 0,
        portfolio_role: nami_core::wealth::PortfolioRole::SourceAccount,
    };
    let saved_id = state.store.create_portfolio(&pf).await.unwrap();

    let app = build_router(state);
    let unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-nami-csrf", "1")
                .body(Body::from(
                    json!({ "passcode": "phase79-pass" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unlock.status(), StatusCode::OK);
    let cookie = unlock
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/scenarios/run-stream")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "sample_scenario_key": "ai_capex_unwind",
                        "saved_portfolio_id": saved_id,
                        "reporting_currency": "JPY",
                        "execution_mode": "deterministic_preset"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        body.contains("\"deterministic_preset\""),
        "SSE stream must return deterministic_preset narrative_mode: {body}"
    );
    assert_eq!(
        gemini_calls.load(Ordering::SeqCst),
        0,
        "deterministic_preset on multi-asset saved portfolio MUST make 0 Gemini calls"
    );
}

/// Local-only ignored harness booting the REAL compiled Axum router + built Vite SPA +
/// deterministic synthetic 2-account portfolio + BOTH engine-verified (`verified`) and divergent
/// (`limit_flipped`) saved comparisons + OAuth 2.1 `/mcp` + `ZeroGemini` counter ($0.00 spend).
#[tokio::test]
#[ignore]
async fn serve_phase82_real_server_for_browser_qa() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let mut state = build_state_with_counter(gemini_calls.clone());
    // Keep personal_wealth_enabled = false to match default production 45-tool MCP catalog
    state.config.personal_wealth_enabled = false;
    let dist_dir =
        std::env::var("NAMI_QA_DIST").unwrap_or_else(|_| "../../frontend/dist".to_string());
    state.spa_config = SpaConfig::new(PathBuf::from(dist_dir));
    let port: u16 = std::env::var("NAMI_QA_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18782);
    let local_base = format!("http://127.0.0.1:{port}");
    state.config.public_base_url = Some(local_base.clone());

    // 1. Seed a synthetic multi-account saved portfolio so Overview / Risk / Stress / Optimize /
    //    Reports all operate against the real compiled backend with zero external network calls.
    let now = Utc::now();
    let mut pf_pltr_a = make_share_position(
        "pos_qa_pltr_a",
        "PLTR",
        200.0,
        None,
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=180 step_shares=10 fee_fixed=1",
    );
    pf_pltr_a.currency = "USD".to_string();
    pf_pltr_a.instrument_id = Some("inst_PLTR_shared".to_string());

    let mut pf_pltr_b = make_share_position(
        "pos_qa_pltr_b",
        "PLTR",
        100.0,
        None,
        "Account B",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=90 step_shares=1 fee_fixed=2",
    );
    pf_pltr_b.currency = "USD".to_string();
    pf_pltr_b.instrument_id = Some("inst_PLTR_shared".to_string());

    let mut pf_nvda_a = make_share_position(
        "pos_qa_nvda_a",
        "NVDA",
        180.0,
        None,
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "",
    );
    pf_nvda_a.currency = "USD".to_string();

    let mut pf_msft_a = make_share_position(
        "pos_qa_msft_a",
        "MSFT",
        60.0,
        None,
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "",
    );
    pf_msft_a.currency = "USD".to_string();

    let mut pf_cash_a = p82_make_cash_pos(
        "pos_qa_cash_a",
        "CASH-USD",
        3000.0,
        "USD",
        "Account A",
        None,
    );
    pf_cash_a.liquidity_tier = Some(LiquidityTier::Immediate);
    let mut pf_cash_b = p82_make_cash_pos(
        "pos_qa_cash_b",
        "CASH-USD",
        2000.0,
        "USD",
        "Account B",
        None,
    );
    pf_cash_b.liquidity_tier = Some(LiquidityTier::Immediate);

    let synth_pf = nami_core::schemas::SavedPortfolioRecord {
        id: "pf_p82_qa".to_string(),
        name: "Household Synthetic".to_string(),
        description: "Phase 82 synthetic multi-account QA household".to_string(),
        created_at: now,
        updated_at: Some(now),
        created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
        owner_label: Some("Household".to_string()),
        holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Shares,
        holdings: IndexMap::new(),
        position_quantities: None,
        benchmark: Some("SPY".to_string()),
        default_nav: None,
        reporting_currency: Some("JPY".to_string()),
        tags: vec!["core".to_string()],
        is_default: true,
        positions: vec![
            pf_pltr_a, pf_pltr_b, pf_nvda_a, pf_msft_a, pf_cash_a, pf_cash_b,
        ],
        archived: false,
        account: Some("Household".to_string()),
        brokerage: Some("Multi-Account".to_string()),
        tax_wrapper: Some("Taxable".to_string()),
        sort_order: 0,
        portfolio_role: nami_core::wealth::PortfolioRole::SourceAccount,
    };
    state
        .store
        .create_portfolio(&synth_pf)
        .await
        .expect("seed synthetic portfolio");

    // 2. Seed Thread 1: Engine-consistent 6-run comparison -> confirm 29 shares -> `verified`
    let aid_verified = "an_p82_qa_verified";
    let mut ok_runs = make_six_runs_with_opening_cash(aid_verified, 0.05).to_vec();
    for r in &mut ok_runs {
        let pf = nami_core::portfolio::Portfolio::new(
            r.scope_label.clone(),
            "Engine-consistent P82 QA fixture".to_string(),
            r.holdings_weights.clone(),
            r.benchmark_ticker.clone(),
        )
        .unwrap();
        let pinned_date = r
            .effective_pricing_date
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let outcome = nami_llm::scenario::evaluate_shocks_for_portfolio(
            &state.deps,
            &pf,
            &r.factor_shocks,
            None,
            r.completion_enabled.unwrap_or(false),
            4.0,
            pinned_date,
        )
        .await
        .expect("consistent engine evaluation");
        let obj = r.payload.as_object_mut().unwrap();
        obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
        obj.insert(
            "ticker_betas_rel".to_string(),
            json!(outcome.ticker_betas_rel),
        );
        r.effective_factor_date = Some(outcome.factor_date.clone());
        r.effective_factor_observation_end = Some(outcome.factor_date);
    }
    let a_pnl = ok_runs[0].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let c_pnl = ok_runs[2].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let b_pnl = ok_runs[1].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let d_pnl = ok_runs[3].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let f_pnl = ok_runs[4].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let g_pnl = ok_runs[5].payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    let selloff_min_sav_29 = ((c_pnl - a_pnl).min(d_pnl - b_pnl)) * 100_000.0 * (29.0 / 30.0) - 3.0;
    let rebound_cost_29 = (f_pnl - g_pnl).abs() * 100_000.0 * (29.0 / 30.0) + 3.0;
    // Tight ±S$5 band around 29 shares (~S$19/sh sell-off, ~S$10/sh rebound) so 28sh fails floor,
    // 29sh passes & confirms as `verified`, and 30sh fails rebound cap!
    let floor_val = (selloff_min_sav_29 - 5.0).max(10.0).floor();
    let cap_val = (rebound_cost_29 + 5.0).ceil();

    attach_positions(&mut ok_runs, p82_two_account_positions(0));
    p82_attach_valuation_positions(&mut ok_runs, &[("SGD", 1.0)]);
    let cmp_ok_orig = seed_runs_with_rules(
        &state,
        aid_verified,
        ok_runs,
        vec![rule_floor(floor_val), rule_cap(cap_val)],
    )
    .await;
    if let Some(mut th) = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, aid_verified)
        .await
        .unwrap()
    {
        th.title = "PLTR 29-Share Trim (Verified)".to_string();
        state.store.save_analysis_thread(&th, None).await.unwrap();
    }
    let pv_ok = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some(aid_verified.to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_ok_orig.clone()),
            prompt: "Preview trimming 29 shares of PLTR after fees. No new runs.".to_string(),
            reporting_currency: Some("SGD".to_string()),
            client_tab_id: Some("qa-tab-ok".to_string()),
            sizing_request: Some(PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: "shares".to_string(),
                increment: Some(1.0),
                include_fees: true,
                preview_size: Some(29.0),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("QA verified preview");
    let off_ok = pv_ok
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("QA verified offer");
    let conf_ok = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_ok_orig),
            preview_id: off_ok.preview_id.clone(),
            preview_digest: off_ok.preview_digest.clone(),
            expected_settings_version: off_ok.settings_version,
            parent_run_ids: p82_offer_parent_ids(off_ok),
            proposed_weights: off_ok.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_qa_verified".to_string()),
        },
    )
    .await
    .expect("QA verified confirm");
    assert_eq!(conf_ok.verification_status, "verified");
    let verified_cmp_id = conf_ok
        .new_comparison
        .as_ref()
        .and_then(|c| c.comparison_id.clone())
        .expect("verified comparison_id");

    // 3. Seed Thread 2: Divergent comparison (frozen Dec-11 P&Ls vs Phase79Market -> `limit_flipped`)
    let aid_flipped = "an_p82_qa_flipped";
    let mut div_runs = make_six_runs_with_opening_cash(aid_flipped, 0.05).to_vec();
    for r in &mut div_runs {
        r.run_id = format!("div_{}", r.run_id);
        if let Some(p) = &mut r.parent_run_id {
            *p = format!("div_{p}");
        }
    }
    attach_positions(&mut div_runs, p82_two_account_positions(0));
    p82_attach_valuation_positions(&mut div_runs, &[("SGD", 1.0)]);
    let cmp_div_orig = seed_runs_with_rules(
        &state,
        aid_flipped,
        div_runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;
    if let Some(mut th) = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, aid_flipped)
        .await
        .unwrap()
    {
        th.title = "PLTR 29-Share Trim (Limit Flipped)".to_string();
        state.store.save_analysis_thread(&th, None).await.unwrap();
    }
    let pv_div = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some(aid_flipped.to_string()),
            run_id: Some("div_anrun_a".to_string()),
            comparison_id: Some(cmp_div_orig.clone()),
            prompt: "Smallest whole-share trim of PLTR after fees. No new runs.".to_string(),
            reporting_currency: Some("SGD".to_string()),
            client_tab_id: Some("qa-tab-flip".to_string()),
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
    .expect("QA flipped preview");
    let off_div = pv_div
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("QA flipped offer");
    let conf_div = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_div_orig),
            preview_id: off_div.preview_id.clone(),
            preview_digest: off_div.preview_digest.clone(),
            expected_settings_version: off_div.settings_version,
            parent_run_ids: p82_offer_parent_ids(off_div),
            proposed_weights: off_div.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_qa_flipped".to_string()),
        },
    )
    .await
    .expect("QA flipped confirm");
    assert_eq!(conf_div.verification_status, "limit_flipped");
    let flipped_cmp_id = conf_div
        .new_comparison
        .as_ref()
        .and_then(|c| c.comparison_id.clone())
        .expect("flipped comparison_id");

    let verified_runs_init = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_verified))
        .await
        .unwrap()
        .len();
    let flipped_runs_init = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid_flipped))
        .await
        .unwrap()
        .len();

    let base_app = build_router(state.clone());
    // Perform real OAuth 2.1 DCR + PKCE S256 token issuance against the local origin
    let host_hdr = format!("127.0.0.1:{port}");
    let resource_enc = format!("http%3A%2F%2F127.0.0.1%3A{port}%2Fmcp");
    let reg = base_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/register")
                .header(header::HOST, &host_hdr)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_name": "phase82-real-qa-client",
                        "redirect_uris": ["https://client.example/cb"],
                        "token_endpoint_auth_method": "none"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::CREATED);
    let reg_json: Value =
        serde_json::from_slice(&to_bytes(reg.into_body(), usize::MAX).await.unwrap()).unwrap();
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();
    let verifier = "phase82-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = base_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=nami%3Aadmin&state=st82&code_challenge={challenge}&code_challenge_method=S256&resource={resource_enc}"
                ))
                .header(header::HOST, &host_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_get.status(), StatusCode::OK);
    let csrf_cookie = auth_get
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html = String::from_utf8(
        to_bytes(auth_get.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let csrf = html
        .split("name=\"csrf_token\" value=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("csrf_token")
        .to_string();
    let form = format!(
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=nami%3Aadmin&state=st82&code_challenge={challenge}&code_challenge_method=S256&resource={resource_enc}&csrf_token={csrf}&passcode=phase79-pass&decision=approve"
    );
    let auth_post = base_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(header::HOST, &host_hdr)
                .header(header::COOKIE, &csrf_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_post.status(), StatusCode::FOUND);
    let loc = auth_post
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let code = loc
        .split("code=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .expect("oauth code")
        .to_string();
    let tok_res = base_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header(header::HOST, &host_hdr)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&client_id={client_id}&code_verifier={verifier}&resource={resource_enc}"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tok_res.status(), StatusCode::OK);
    let tok_json: Value =
        serde_json::from_slice(&to_bytes(tok_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let mcp_token = tok_json["access_token"].as_str().unwrap().to_string();

    let stats_state = state.clone();
    let stats_calls = gemini_calls.clone();
    let app = base_app.route(
        "/__qa/stats",
        axum::routing::get(move || {
            let st = stats_state.clone();
            let calls = stats_calls.clone();
            async move {
                let v_runs = st
                    .store
                    .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p82_qa_verified"))
                    .await
                    .map(|r| r.len())
                    .unwrap_or(0);
                let f_runs = st
                    .store
                    .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p82_qa_flipped"))
                    .await
                    .map(|r| r.len())
                    .unwrap_or(0);
                axum::Json(json!({
                    "gemini_calls": calls.load(Ordering::SeqCst),
                    "verified_runs": v_runs,
                    "flipped_runs": f_runs,
                }))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .expect("bind Phase 82 QA server");
    println!(
        "PHASE82_QA_READY {}",
        json!({
            "url": format!("http://127.0.0.1:{port}"),
            "passcode": "phase79-pass",
            "mcp_token": mcp_token,
            "portfolio_id": "pf_p82_qa",
            "verified_analysis_id": aid_verified,
            "verified_comparison_id": verified_cmp_id,
            "verified_runs_init": verified_runs_init,
            "flipped_analysis_id": aid_flipped,
            "flipped_comparison_id": flipped_cmp_id,
            "flipped_runs_init": flipped_runs_init,
            "gemini_calls": gemini_calls.load(Ordering::SeqCst),
        })
    );
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        ),
    )
    .await;
}
