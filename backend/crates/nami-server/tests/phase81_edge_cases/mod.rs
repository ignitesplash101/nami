//! Phase 81 Backend Financial Edge Cases (Cases A–E).
//!
//! Included from `phase79_exact_preview_and_quantity_sizing.rs` so it shares the
//! synthetic six-run fixtures, HTTP router, and MCP helpers.

use super::*;

fn p81_offer_parent_ids(offer: &nami_core::analysis::MultiMarketTestOffer) -> Vec<String> {
    offer
        .child_market_plans
        .iter()
        .map(|p| p.parent_run_id.clone())
        .collect()
}

fn p81_standard_positions_shared_instrument(reversed: bool) -> Vec<PositionRecord> {
    let mut pos_a = make_share_position(
        "pos_pltr_a",
        "PLTR",
        200.0,
        Some(100.0),
        "Account A",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=180 step_shares=10 fee_fixed=1",
    );
    pos_a.instrument_id = Some("inst_PLTR_shared".to_string());

    let mut pos_b = make_share_position(
        "pos_pltr_b",
        "PLTR",
        100.0,
        Some(100.0),
        "Account B",
        Some("taxable"),
        Some(LiquidityTier::Liquid),
        "locked_shares=90 step_shares=1 fee_fixed=2",
    );
    pos_b.instrument_id = Some("inst_PLTR_shared".to_string());

    if reversed {
        vec![pos_b, pos_a]
    } else {
        vec![pos_a, pos_b]
    }
}

fn p81_attach_valuation_positions(runs: &mut [AnalysisRunRecord], fx_to_sgd: &[(&str, f64)]) {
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

fn p81_make_cash_position(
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
        instrument_name: format!("{ticker} Cash"),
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

/// Case A: B fully locked (100/100) + A has 20 unlocked in steps of 10.
/// "Can I trim another two?" MUST answer No (step-grid unreachable, NOT unlocked < 2)
/// in both EN and JA, while 10 shares answers Yes. Also tests mixed-step gaps (step 6 + step 10:
/// 14 is unreachable, 16 is reachable) and explicit 2-share EditPosition rejection (422).
#[tokio::test]
async fn phase81_case_a_inventory_step_grid_and_gaps_en_ja() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    let mut runs = make_six_runs("an_p81_case_a").to_vec();
    let positions = vec![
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
            "locked_shares=100 step_shares=1 fee_fixed=2",
        ),
    ];
    attach_positions(&mut runs, positions);
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let cmp_id = seed_runs_with_rules(&state, "an_p81_case_a", runs, rules).await;
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p81_case_a"))
        .await
        .unwrap()
        .len();

    // 1) EN: "Can I trim another two?" -> MUST be No (20 unlocked in step 10 cannot make 2).
    let ans_en_2 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_id.clone()),
            prompt: "How many shares are left in each account, and can I trim another two?"
                .to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("EN inventory query for 2 shares");

    let feas_fact_en_2 = ans_en_2
        .facts
        .iter()
        .find(|f| f.metric == "additional_trim_feasibility")
        .expect("additional_trim_feasibility fact");
    assert_eq!(
        feas_fact_en_2.value_display, "No",
        "Case A EN: 2 shares MUST be infeasible when B is 100/100 locked and A is step 10; got answer:\n{}",
        ans_en_2.answer_markdown
    );
    assert!(
        ans_en_2.answer_markdown.contains("**No**"),
        "EN answer must explicitly say No:\n{}",
        ans_en_2.answer_markdown
    );
    assert!(
        !ans_en_2
            .answer_markdown
            .contains("only **20 unlocked share(s)** remain"),
        "EN answer must NOT falsely claim 'only 20 unlocked' as if 20 < 2; got:\n{}",
        ans_en_2.answer_markdown
    );

    // 2) JA: "あと2株減らせますか？" -> MUST be いいえ and NOT say "2株に不足".
    let ans_ja_2 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_id.clone()),
            prompt: "各口座に何株残っていますか？あと2株減らせますか？".to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("JA inventory query for 2 shares");

    let feas_fact_ja_2 = ans_ja_2
        .facts
        .iter()
        .find(|f| f.metric == "additional_trim_feasibility")
        .expect("JA additional_trim_feasibility fact");
    assert_eq!(
        feas_fact_ja_2.value_display, "No",
        "Case A JA: 2 shares MUST be infeasible; got:\n{}",
        ans_ja_2.answer_markdown
    );
    assert!(
        ans_ja_2.answer_markdown.contains("いいえ")
            && !ans_ja_2.answer_markdown.contains("2株に不足"),
        "JA answer must reject due to step constraint, not '2株に不足':\n{}",
        ans_ja_2.answer_markdown
    );

    // 3) Control: 10 shares MUST be feasible (Yes)!
    let ans_en_10 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_id.clone()),
            prompt: "How many shares are left in each account, and can I trim another 10?"
                .to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("EN inventory query for 10 shares");
    let feas_fact_en_10 = ans_en_10
        .facts
        .iter()
        .find(|f| f.metric == "additional_trim_feasibility")
        .expect("10-share feasibility fact");
    assert_eq!(
        feas_fact_en_10.value_display, "Yes",
        "Control: 10 shares MUST be feasible from Account A (step 10)"
    );

    // 4) Mixed steps with gap: A 18 unlocked step 6 (0,6,12,18) + B 10 unlocked step 10 (0,10).
    //    Reachable: 0, 6, 10, 12, 16, 18, 22, 28. 14 is in a gap (No); 16 = 6+10 is reachable (Yes).
    let gap_state = build_state_with_counter(gemini_calls.clone());
    let mut gap_runs = make_six_runs("an_p81_case_a_gap").to_vec();
    attach_positions(
        &mut gap_runs,
        vec![
            make_share_position(
                "pos_gap_a",
                "PLTR",
                200.0,
                Some(100.0),
                "Account A",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=182 step_shares=6 fee_fixed=1",
            ),
            make_share_position(
                "pos_gap_b",
                "PLTR",
                100.0,
                Some(100.0),
                "Account B",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=90 step_shares=10 fee_fixed=2",
            ),
        ],
    );
    let gap_cmp = seed_runs_with_rules(
        &gap_state,
        "an_p81_case_a_gap",
        gap_runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;

    let ans_gap_14 = ask_analysis(
        &gap_state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a_gap".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(gap_cmp.clone()),
            prompt: "How many shares are left in each account, and can I trim another 14?"
                .to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("gap 14 query");
    assert_eq!(
        ans_gap_14
            .facts
            .iter()
            .find(|f| f.metric == "additional_trim_feasibility")
            .unwrap()
            .value_display,
        "No",
        "14 shares is in the mixed-step gap [0,6,10,12,16,18,22,28] and MUST be No"
    );

    let ans_gap_16 = ask_analysis(
        &gap_state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a_gap".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(gap_cmp),
            prompt: "How many shares are left in each account, and can I trim another 16?"
                .to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("gap 16 query");
    assert_eq!(
        ans_gap_16
            .facts
            .iter()
            .find(|f| f.metric == "additional_trim_feasibility")
            .unwrap()
            .value_display,
        "Yes",
        "16 shares = 6 (A) + 10 (B) MUST be Yes"
    );

    // 5) Explicit EditPosition mutation for 2 shares when A is step 10 & B is locked -> MUST fail (422).
    let edit_err = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            analysis_id: Some("an_p81_case_a".to_string()),
            run_id: Some("anrun_a".to_string()),
            comparison_id: Some(cmp_id),
            prompt: "Trim another 2 shares of PLTR to CASH-USD and rerun.".to_string(),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await;
    assert!(
        edit_err.is_err(),
        "Explicit 2-share trim MUST fail when only step-10 shares exist in Account A"
    );

    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some("an_p81_case_a"))
        .await
        .unwrap()
        .len();
    assert_eq!(runs_before, runs_after, "zero new runs written");
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// Case B: On a real confirmed PLTR child (with PLTR sizing_provenance A=180, B=91),
/// requesting an absent ticker (AAPL, ORCL, or weight-only NVDA) MUST NOT attribute
/// PLTR's 180/91 shares or fee summary to the absent ticker.
#[tokio::test]
async fn phase81_case_b_absent_ticker_inventory_never_inherits_pltr_provenance() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    let aid = "an_p81_case_b";
    let mut runs = make_six_runs(aid).to_vec();
    attach_positions(&mut runs, p81_standard_positions_shared_instrument(false));
    p81_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let cmp_id = seed_runs_with_rules(&state, aid, runs, rules).await;

    // Preview & confirm real 29-share PLTR child so child has authentic SizingExecutionProvenance.
    let pre = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest whole-share trim of PLTR after fees? No new runs."
                .to_string(),
            analysis_id: Some(aid.to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            client_tab_id: Some("tab-case-b".to_string()),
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
    .expect("Case B preview");
    let offer = pre
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("Case B offer");

    let exec = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer.preview_id.clone(),
            preview_digest: offer.preview_digest.clone(),
            expected_settings_version: offer.settings_version,
            parent_run_ids: p81_offer_parent_ids(offer),
            proposed_weights: offer.proposed_weights.clone(),
            size_label: "Trim PLTR 29 shares".to_string(),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            request_id: Some("req_case_b".to_string()),
        },
    )
    .await
    .expect("Case B confirm");
    let child_id = exec.created_runs[0].run_id.clone();
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
        .await
        .unwrap()
        .len();

    for (absent_tk, q) in [
        (
            "AAPL",
            "How many shares are left in each account for AAPL, and can I trim another two?",
        ),
        (
            "ORCL",
            "How many shares of ORCL are left in each account, and can I trim another two?",
        ),
        ("NVDA", "How many shares are left in each account for NVDA?"),
    ] {
        let ans = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.to_string()),
                run_id: Some(child_id.clone()),
                comparison_id: Some(cmp_id.clone()),
                prompt: q.to_string(),
                reporting_currency: Some("SGD".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("absent ticker query");

        assert!(
            !ans.answer_markdown.contains("180") && !ans.answer_markdown.contains("91"),
            "Case B ({absent_tk}): MUST NOT attribute PLTR's 180 or 91 shares to {absent_tk}! Got:\n{}",
            ans.answer_markdown
        );
        assert!(
            ans.answer_markdown.contains(absent_tk),
            "Case B ({absent_tk}): answer must identify requested missing ticker {absent_tk}; got:\n{}",
            ans.answer_markdown
        );
        assert!(
            ans.facts
                .iter()
                .all(|f| f.metric != "account_share_inventory"),
            "Case B ({absent_tk}): must return zero unrelated account inventory facts; got: {:?}",
            ans.facts
        );
    }

    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
        .await
        .unwrap()
        .len();
    assert_eq!(runs_before, runs_after, "zero new runs written");
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// Case C: Shared `instrument_id` on Account A & Account B + reversed parent position order
/// `[B (100), A (200)]` relative to legs `[A, B]`.
/// Applying the 29-share plan MUST produce A=180, B=91, total=271, unlocked=1 (invariant across
/// `[A, B]` and `[B, A]` permutations) in both `resolved_positions` and `valuation_positions`,
/// and survive reload + follow-up inventory question.
#[tokio::test]
async fn phase81_case_c_shared_instrument_reversed_parent_permutation_invariant() {
    for (tag, reversed) in [("forward", false), ("reversed", true)] {
        let gemini_calls = Arc::new(AtomicUsize::new(0));
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = format!("an_p81_case_c_{tag}");
        let positions = p81_standard_positions_shared_instrument(reversed);
        let mut runs = make_six_runs(&aid).to_vec();
        attach_positions(&mut runs, positions);
        p81_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let rules = vec![rule_floor(650.0), rule_cap(350.0)];
        let cmp_id = seed_runs_with_rules(&state, &aid, runs, rules).await;

        let explicit_accts_a_then_b = vec![
            SizingAccountConfig {
                account_id: "Account A".to_string(),
                account_label: Some("Account A".to_string()),
                instrument_id: Some("inst_PLTR_shared".to_string()),
                total_shares: 200.0,
                locked_shares: 180.0,
                step_shares: Some(10.0),
                fee_fixed_reporting: Some(1.0),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
            SizingAccountConfig {
                account_id: "Account B".to_string(),
                account_label: Some("Account B".to_string()),
                instrument_id: Some("inst_PLTR_shared".to_string()),
                total_shares: 100.0,
                locked_shares: 90.0,
                step_shares: Some(1.0),
                fee_fixed_reporting: Some(2.0),
                unit_price_reporting: Some(100.0),
                ..Default::default()
            },
        ];

        let preview_resp = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid.clone()),
                run_id: Some("anrun_a".to_string()),
                comparison_id: Some(cmp_id.clone()),
                prompt: "What is the smallest whole-share trim of PLTR after fees? No new runs."
                    .to_string(),
                reporting_currency: Some("SGD".to_string()),
                client_tab_id: Some(format!("tab-case-c-{tag}")),
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "shares".to_string(),
                    increment: Some(1.0),
                    include_fees: true,
                    account_constraints: explicit_accts_a_then_b,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("Case C preview");

        let ps = preview_resp
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap();
        let offer = ps
            .multi_market_test_offer
            .as_ref()
            .expect("Case C confirmable offer");
        assert!(
            (offer.size_value - 29.0).abs() < 1e-9,
            "expected 29 shares for {tag}"
        );

        let confirm_resp = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id.clone()),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p81_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some(format!("req_case_c_{tag}")),
            },
        )
        .await
        .expect("Case C confirm");
        assert_eq!(confirm_resp.created_runs.len(), 3);

        // Reload first child directly from storage and inspect per-account ending shares!
        let child_id = confirm_resp.created_runs[0].run_id.clone();
        let reloaded = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &child_id)
            .await
            .expect("storage lookup")
            .expect("reloaded child");

        let pos_a = reloaded
            .resolved_positions
            .iter()
            .find(|p| p.account.as_deref() == Some("Account A") && p.ticker == "PLTR")
            .expect("Account A PLTR position");
        let pos_b = reloaded
            .resolved_positions
            .iter()
            .find(|p| p.account.as_deref() == Some("Account B") && p.ticker == "PLTR")
            .expect("Account B PLTR position");

        assert!(
            (pos_a.quantity - 180.0).abs() < 1e-6,
            "Case C ({tag}): Account A MUST end at 180 shares (not swapped to 91!); got {}",
            pos_a.quantity
        );
        assert!(
            (pos_b.quantity - 91.0).abs() < 1e-6,
            "Case C ({tag}): Account B MUST end at 91 shares (not swapped to 180!); got {}",
            pos_b.quantity
        );

        // Also check valuation_positions agree!
        let vps = reloaded.payload["valuation_positions"]
            .as_array()
            .expect("valuation_positions");
        let vp_a = vps
            .iter()
            .find(|v| {
                v["account"].as_str() == Some("Account A") && v["ticker"].as_str() == Some("PLTR")
            })
            .expect("vp Account A");
        let vp_b = vps
            .iter()
            .find(|v| {
                v["account"].as_str() == Some("Account B") && v["ticker"].as_str() == Some("PLTR")
            })
            .expect("vp Account B");
        assert!(
            (vp_a["quantity"].as_f64().unwrap() - 180.0).abs() < 1e-6,
            "Case C ({tag}): valuation_positions Account A must be 180; got {}",
            vp_a["quantity"]
        );
        assert!(
            (vp_b["quantity"].as_f64().unwrap() - 91.0).abs() < 1e-6,
            "Case C ({tag}): valuation_positions Account B must be 91; got {}",
            vp_b["quantity"]
        );

        // Follow-up read-only inventory question on the reloaded child
        let inv = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                analysis_id: Some(aid),
                run_id: Some(child_id),
                comparison_id: Some(cmp_id),
                prompt: "How many shares are left in each account, and can I trim another two?"
                    .to_string(),
                reporting_currency: Some("SGD".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("Case C follow-up inventory");

        let fact_a = inv
            .facts
            .iter()
            .find(|f| f.label.contains("Account A"))
            .expect("Account A fact");
        let fact_b = inv
            .facts
            .iter()
            .find(|f| f.label.contains("Account B"))
            .expect("Account B fact");
        assert!(
            fact_a
                .value_display
                .contains("180 shares (180 locked, 0 unlocked)"),
            "Case C ({tag}): Account A fact wrong: {}",
            fact_a.value_display
        );
        assert!(
            fact_b
                .value_display
                .contains("91 shares (90 locked, 1 unlocked)"),
            "Case C ({tag}): Account B fact wrong: {}",
            fact_b.value_display
        );
        let fact_tot = inv
            .facts
            .iter()
            .find(|f| f.metric == "total_share_inventory")
            .expect("total fact");
        assert!(
            fact_tot.value_display.contains("271 shares (1 unlocked)"),
            "Case C ({tag}): Total fact wrong: {}",
            fact_tot.value_display
        );
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
    }
}

/// Case D: 5% opening cash (`S$5,000`, funded by lowering VTI to 10%) with an existing
/// matching cash row in BOTH `resolved_positions` and `payload["valuation_positions"]`.
/// Tests BOTH same-currency (`SGD`) and converted-currency (`USD` @ `1.34 SGD/USD`) cash
/// instruments, proving net proceeds `+S$2,897` are reconciled EXACTLY ONCE (`S$7,897`,
/// NEVER double-counted to `S$10,794` in `valuation_positions`), plus `add` direction.
#[tokio::test]
async fn phase81_case_d_opening_cash_reconciled_once_same_and_converted_ccy() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    // D1: Same-currency existing CASH-USD row (currency="SGD", qty=5000, manual_mv=5000)
    {
        let aid = "an_p81_case_d_same_ccy";
        let mut runs = make_six_runs_with_opening_cash(aid, 0.05).to_vec();
        let mut positions = p81_standard_positions_shared_instrument(false);
        positions.push(p81_make_cash_position(
            "pos_cash_usd",
            "CASH-USD",
            5000.0,
            "SGD",
            "Account A",
            Some(5000.0),
        ));
        attach_positions(&mut runs, positions);
        p81_attach_valuation_positions(&mut runs, &[("SGD", 1.0)]);
        let rules = vec![rule_floor(650.0), rule_cap(350.0)];
        let cmp_id = seed_runs_with_rules(&state, aid, runs, rules).await;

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
                client_tab_id: Some("tab-case-d1".to_string()),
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
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p81_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_case_d1".to_string()),
            },
        )
        .await
        .expect("D1 confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();

        let cash_pos_total: f64 = child
            .resolved_positions
            .iter()
            .filter(|p| p.ticker.eq_ignore_ascii_case("CASH-USD"))
            .map(|p| p.quantity)
            .sum();
        assert!(
            (cash_pos_total - 7897.0).abs() < 1e-4,
            "D1 resolved_positions cash must be S$7,897.00; got {cash_pos_total}"
        );

        let vps = child.payload["valuation_positions"]
            .as_array()
            .expect("D1 valuation_positions");
        let cash_vp_total: f64 = vps
            .iter()
            .filter(|v| {
                v["ticker"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case("CASH-USD"))
            })
            .filter_map(|v| v["reporting_market_value"].as_f64())
            .sum();
        assert!(
            (cash_vp_total - 7897.0).abs() < 1e-4,
            "Case D1 BUG: valuation_positions cash MUST be S$7,897.00 (NOT double-counted S$10,794!); got {cash_vp_total}; rows: {vps:?}"
        );

        // Also verify manual_market_value wasn't left stale at 5000.0
        for cp in child
            .resolved_positions
            .iter()
            .filter(|p| p.ticker.eq_ignore_ascii_case("CASH-USD"))
        {
            if let Some(mmv) = cp.manual_market_value {
                assert!(
                    (mmv - cp.quantity).abs() < 1e-4,
                    "D1 manual_market_value stale ({mmv}) vs quantity ({})",
                    cp.quantity
                );
            }
        }
    }

    // D2: Converted real cash instrument (`USD` cash @ 1.34 SGD/USD = 3731.343284 USD = S$5,000)
    {
        let state = build_state_with_counter(gemini_calls.clone());
        let aid = "an_p81_case_d_fx_ccy";
        let usd_to_sgd = 1.34_f64;
        let opening_usd_qty = 5000.0 / usd_to_sgd;
        let mut runs = make_six_runs_with_opening_cash(aid, 0.05).to_vec();
        for r in &mut runs {
            r.fx_rates_to_reporting
                .insert("USD".to_string(), usd_to_sgd);
            r.fx_rates_to_reporting.insert("SGD".to_string(), 1.0);
        }
        let mut positions = p81_standard_positions_shared_instrument(false);
        positions.push(p81_make_cash_position(
            "pos_cash_usd_fx",
            "CASH-USD",
            opening_usd_qty,
            "USD",
            "Account A",
            None,
        ));
        attach_positions(&mut runs, positions);
        p81_attach_valuation_positions(&mut runs, &[("SGD", 1.0), ("USD", usd_to_sgd)]);
        let rules = vec![rule_floor(650.0), rule_cap(350.0)];
        let cmp_id = seed_runs_with_rules(&state, aid, runs, rules).await;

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
                client_tab_id: Some("tab-case-d2".to_string()),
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
        .expect("D2 preview");
        let offer = preview
            .comparison
            .as_ref()
            .unwrap()
            .position_sizing
            .as_ref()
            .unwrap()
            .multi_market_test_offer
            .as_ref()
            .expect("D2 offer");

        let confirmed = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: Some(cmp_id),
                preview_id: offer.preview_id.clone(),
                preview_digest: offer.preview_digest.clone(),
                expected_settings_version: offer.settings_version,
                parent_run_ids: p81_offer_parent_ids(offer),
                proposed_weights: offer.proposed_weights.clone(),
                size_label: "Trim PLTR 29 shares".to_string(),
                reporting_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                request_id: Some("req_case_d2".to_string()),
            },
        )
        .await
        .expect("D2 confirm");

        let child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &confirmed.created_runs[0].run_id)
            .await
            .unwrap()
            .unwrap();

        let cash_usd_sgd: f64 = child
            .resolved_positions
            .iter()
            .filter(|p| p.ticker.eq_ignore_ascii_case("CASH-USD"))
            .map(|p| {
                if p.currency.eq_ignore_ascii_case("USD") {
                    p.quantity * usd_to_sgd
                } else {
                    p.quantity
                }
            })
            .sum();
        assert!(
            (cash_usd_sgd - 7897.0).abs() < 1e-3,
            "D2 converted cash in resolved_positions must equal S$7,897.00; got S${cash_usd_sgd:.4}"
        );

        let vps = child.payload["valuation_positions"]
            .as_array()
            .expect("D2 valuation_positions");
        let cash_vp_sgd: f64 = vps
            .iter()
            .filter(|v| {
                v["ticker"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case("CASH-USD"))
            })
            .filter_map(|v| v["reporting_market_value"].as_f64())
            .sum();
        assert!(
            (cash_vp_sgd - 7897.0).abs() < 1e-3,
            "Case D2 BUG: converted cash in valuation_positions MUST be S$7,897.00 (no double-count); got S${cash_vp_sgd:.4}; rows: {vps:?}"
        );
    }

    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// Case E: Original S$30,000 sleeve (`30%` of `S$100,000`, `300` shares) with BOTH Account A
/// and Account B marks set to `S$100.40` (`300 * 100.40 = S$30,120`, a 0.4% gap).
/// Previously passed the 0.5% tolerance and produced a confirmable 29-share plan whose legs
/// summed to `S$2,911.60` while the summary said `S$2,900.00`!
/// MUST fail closed (block `mark_mismatch`, zero confirmable offer) and NEVER authorize
/// conflicting leg vs summary cash totals.
#[test]
fn phase81_case_e_mark_100_40_never_authorizes_conflicting_leg_vs_summary_cash() {
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let runs = make_six_runs("an_p81_case_e").to_vec();
    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matched matrix");

    let accts_100_40 = vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 200.0,
            locked_shares: 180.0,
            step_shares: Some(10.0),
            fee_fixed_reporting: Some(1.0),
            unit_price_reporting: Some(100.40),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 100.0,
            locked_shares: 90.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(2.0),
            unit_price_reporting: Some(100.40),
            ..Default::default()
        },
    ];

    let req = PositionSizingRequest {
        ticker: Some("PLTR".to_string()),
        proceeds_ticker: Some("CASH-USD".to_string()),
        direction: Some("trim".to_string()),
        size_unit: "shares".to_string(),
        increment: Some(1.0),
        include_fees: true,
        objective: "smallest_change".to_string(),
        account_constraints: accts_100_40,
        ..Default::default()
    };

    let res =
        compute_feasible_position_size(&runs, &mat, &rules, &req, Some("ancmp_p81_e"), "SGD", "en");

    if res.multi_market_test_offer.is_some() {
        let pt = res
            .recommended_point
            .as_ref()
            .expect("recommended point when offer exists");
        let fs = pt.fee_summary.as_ref().expect("fee summary");
        let legs_gross: f64 = pt
            .account_legs
            .iter()
            .map(|l| l.gross_value_reporting)
            .sum();
        let legs_net: f64 = pt
            .account_legs
            .iter()
            .map(|l| l.net_cash_delta_reporting)
            .sum();
        panic!(
            "Case E BUG: S$100.40 mark against S$30,000 sleeve produced confirmable offer! \
             legs_gross={legs_gross:.2} vs summary_gross={:.2}; legs_net={legs_net:.2} vs summary_net={:.2}",
            fs.gross_transfer_reporting, fs.net_cash_delta_reporting
        );
    }

    assert_eq!(
        res.proof_status, "missing_data",
        "Case E must block with proof_status=missing_data; got {}",
        res.proof_status
    );
    assert!(
        !res.confirmable,
        "Case E must set confirmable=false when marks disagree with sleeve value"
    );
    let joined = format!(
        "{} {} {}",
        res.headline,
        res.summary_markdown,
        res.warnings.join(" ")
    )
    .to_lowercase();
    assert!(
        joined.contains("mismatch") || joined.contains("reconcil") || joined.contains("mark"),
        "Case E must identify mark mismatch; got: {joined}"
    );
}
