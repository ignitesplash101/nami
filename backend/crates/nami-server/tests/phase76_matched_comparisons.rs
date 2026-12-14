//! Phase 76: Matched Portfolio-vs-Assumptions Comparisons, Exact Entry/Exit Attribution,
//! Role-Aware Currency/Language Parsing & Multi-Case Persistence Suite.
//!
//! Covers the exact 5-run synthetic acceptance fixture (A, B, C, D, E):
//!   S$100,000 hypothetical book, 4W curated AI Capex Unwind, pricing/FX 2026-12-11, factor bar 2026-12-07.
//!   Holdings: PLTR 30%, NVDA 30%, MSFT 25%, VTI 15%.
//!   A. Full book, original shocks. P&L -S$18,205.26.
//!   B. Full book, edited shocks (USDJPY -8% [ln 0.92], TNX +30 bp). P&L -S$18,113.69.
//!   C. From A, trim 10% of PLTR (27% PLTR + 3% CASH-USD), original shocks. P&L -S$17,509.12.
//!   D. From B, identical trim (27% PLTR + 3% CASH-USD), edited shocks, locks kept. P&L -S$17,432.38.
//!   E. From A, exit all PLTR (30% CASH-USD), original shocks fixed. P&L -S$11,243.83.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisActionKind, AnalysisKind, AnalysisOperationKind, AnalysisRunRecord,
    AnalysisThreadRecord, SelectionContext, ANALYSIS_CATALOG_VERSION,
    ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{
    build_redacted_review_context, run_deterministic_diagnostics, PredictiveRefreshSingleFlight,
    ScenarioEngineDeps, ScenarioSingleFlight,
};
use nami_server::analysis_compare::{
    compute_comparison_set, compute_ordered_comparison, CompareRequestOptions,
};
use nami_server::analysis_nl::{extract_currency, parse_analysis_prompt};
use nami_server::analysis_service::{
    ask_analysis, complete_matrix_cell_run, AskAnalysisInput, DEFAULT_ANALYSIS_OWNER,
};
use nami_server::build_router;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

fn sgd_fx_rates() -> IndexMap<String, f64> {
    let mut rates = IndexMap::new();
    rates.insert("USD".to_string(), 1.29760003);
    rates.insert("SGD".to_string(), 1.0);
    rates.insert("JPY".to_string(), 1.29760003 / 161.5599976);
    rates
}

fn orig_shocks() -> IndexMap<String, f64> {
    let mut s = IndexMap::new();
    s.insert("SPY".into(), -0.10);
    s.insert("XLK".into(), -0.18);
    s.insert("SMH".into(), -0.22);
    s.insert("QQQ".into(), -0.14);
    s.insert("VIX".into(), 0.45);
    s.insert("HYG".into(), -0.04);
    s.insert("USDJPY".into(), 0.98_f64.ln());
    s.insert("TNX".into(), -0.0020);
    s
}

fn edited_shocks() -> IndexMap<String, f64> {
    let mut s = orig_shocks();
    s.insert("USDJPY".into(), 0.92_f64.ln());
    s.insert("TNX".into(), 0.0030);
    s
}

/// Construct exact full-precision synthetic runs A, B, C, D, E matching Section "THE ACCEPTANCE CASE".
///
/// Exact holding contributions (% of S$100,000 NAV):
///   A (original shocks, full book):
///     PLTR -0.06961430 (-S$6,961.43)
///     NVDA -0.06400000 (-S$6,400.00)
///     MSFT -0.03200000 (-S$3,200.00)
///     VTI  -0.01643830 (-S$1,643.83)
///     Total = -0.18205260 (-S$18,205.26)
///   B (edited shocks, full book):
///     PLTR -0.06813110 (-S$6,813.11; delta +S$148.32)
///     NVDA -0.06716530 (-S$6,716.53; delta -S$316.53)
///     MSFT -0.02935700 (-S$2,935.70; delta +S$264.30)
///     VTI  -0.01648350 (-S$1,648.35; delta -S$4.52)
///     Total = -0.18113690 (-S$18,113.69; delta +S$91.57)
///   C (original shocks, PLTR 27%, CASH-USD 3%):
///     PLTR = 0.9 * -0.06961430 = -0.06265287 (-S$6,265.29)
///     CASH-USD = 0.0
///     Total = -0.17509117 (-S$17,509.12; C - A = +S$696.143)
///   D (edited shocks, PLTR 27%, CASH-USD 3%):
///     PLTR = 0.9 * -0.06813110 = -0.06131799 (-S$6,131.80)
///     CASH-USD = 0.0
///     Total = -0.17432379 (-S$17,432.38; D - B = +S$681.311; (D-B)-(C-A) = -S$14.832)
///   E (original shocks, PLTR 0% exited, CASH-USD 30%):
///     NVDA -0.06400000 + tiny 2e-8 drift simulating live re-estimation noise
///     MSFT -0.03200000
///     VTI  -0.01643830 - tiny 2e-8 drift
///     CASH-USD 0.0
///     Total = -0.11243830 (-S$11,243.83; E - A = +S$6,961.43)
fn make_synthetic_five_runs() -> [AnalysisRunRecord; 5] {
    let now = Utc::now();
    let fx_rates = sgd_fx_rates();

    let build = |id: &str,
                 parent: Option<&str>,
                 label: &str,
                 op: AnalysisOperationKind,
                 weights: Vec<(&str, f64)>,
                 shocks: IndexMap<String, f64>,
                 locks: Vec<&str>,
                 by_tk: Vec<(&str, f64)>,
                 by_fac_direct: Vec<(&str, f64)>,
                 by_fac_shapley: Vec<(&str, f64)>| {
        let total_pnl: f64 = by_tk.iter().map(|(_, v)| *v).sum();
        let mut holdings_weights = IndexMap::new();
        for (k, v) in weights {
            holdings_weights.insert(k.to_string(), v);
        }
        let mut by_tk_map = serde_json::Map::new();
        for (k, v) in by_tk {
            by_tk_map.insert(k.to_string(), json!(v));
        }
        let mut by_fac_map = serde_json::Map::new();
        for (k, v) in by_fac_direct {
            by_fac_map.insert(k.to_string(), json!(v));
        }
        let mut by_shap_map = serde_json::Map::new();
        for (k, v) in by_fac_shapley {
            by_shap_map.insert(k.to_string(), json!(v));
        }
        AnalysisRunRecord {
            run_id: id.to_string(),
            analysis_id: "an_p76_synth".to_string(),
            parent_run_id: parent.map(ToString::to_string),
            owner_id: "owner_test".to_string(),
            branch_label: label.to_string(),
            operation_kind: op,
            analysis_kind: AnalysisKind::Stress,
            scope_label: "Synthetic SGD Book".to_string(),
            selector: Default::default(),
            holdings_basis: "hypothetical_weights".to_string(),
            holdings_weights,
            resolved_positions: Vec::new(),
            nav_reporting: Some(100_000.0),
            reporting_currency: "SGD".to_string(),
            fx_rates_to_reporting: fx_rates.clone(),
            fx_snapshot: None,
            request_id: None,
            request_fingerprint: None,
            data_complete: Some(true),
            excluded_balance_count: 0,
            requested_as_of_date: Some("2026-12-11".to_string()),
            effective_pricing_date: Some("2026-12-11".to_string()),
            effective_fx_date: Some("2026-12-11".to_string()),
            effective_factor_date: Some("2026-12-07".to_string()),
            effective_factor_observation_end: None,
            completion_enabled: None,
            horizon_label: "4W".to_string(),
            benchmark_ticker: Some("SPY".to_string()),
            factor_shocks: shocks,
            factor_units: IndexMap::new(),
            locked_factors: locks.into_iter().map(ToString::to_string).collect(),
            assumptions_summary: Vec::new(),
            assumption_diff: Vec::new(),
            model_version: "0.3.0".to_string(),
            seed: None,
            sampler_version: None,
            seed_exact: true,
            cache_key: None,
            input_pin_hash: format!("hash_{id}"),
            run_manifest: None,
            coverage: None,
            warnings: Vec::new(),
            payload: json!({
                "portfolio_pnl": {
                    "total_pnl": total_pnl,
                    "by_ticker_total": by_tk_map,
                    "by_factor_naive": by_fac_map,
                    "by_factor_conditional_shapley": by_shap_map,
                }
            }),
            default_chart_id: None,
            charts: Vec::new(),
            reviews: Vec::new(),
            created_at: now,
            expires_at: None,
        }
    };

    let run_a = build(
        "anrun_a",
        None,
        "AI Capex Unwind (Original)",
        AnalysisOperationKind::Origin,
        vec![
            ("PLTR", 0.30),
            ("NVDA", 0.30),
            ("MSFT", 0.25),
            ("VTI", 0.15),
        ],
        orig_shocks(),
        vec![],
        vec![
            ("PLTR", -0.06961430),
            ("NVDA", -0.06400000),
            ("MSFT", -0.03200000),
            ("VTI", -0.01643830),
        ],
        vec![
            ("SPY", -0.07200000),
            ("XLK", -0.06000000),
            ("SMH", -0.04200000),
            ("USDJPY", -0.00500000),
            ("TNX", -0.00305260),
        ],
        vec![
            ("SPY", -0.07000000),
            ("XLK", -0.06100000),
            ("SMH", -0.04300000),
            ("USDJPY", -0.00450000),
            ("TNX", -0.00355260),
        ],
    );

    let run_b = build(
        "anrun_b",
        Some("anrun_a"),
        "Edited Shocks (USDJPY -8%, TNX +30bp)",
        AnalysisOperationKind::Branch,
        vec![
            ("PLTR", 0.30),
            ("NVDA", 0.30),
            ("MSFT", 0.25),
            ("VTI", 0.15),
        ],
        edited_shocks(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", -0.06813110),
            ("NVDA", -0.06716530),
            ("MSFT", -0.02935700),
            ("VTI", -0.01648350),
        ],
        vec![
            ("SPY", -0.07200000),
            ("XLK", -0.06000000),
            ("SMH", -0.04200000),
            ("USDJPY", -0.00232600), // +0.00267400 = +S$267.40
            ("TNX", -0.00481090),    // -0.00175830 = -S$175.83
        ],
        vec![
            ("SPY", -0.07000000),
            ("XLK", -0.06100000),
            ("SMH", -0.04300000),
            ("USDJPY", -0.00210000),
            ("TNX", -0.00503690),
        ],
    );

    let run_c = build(
        "anrun_c",
        Some("anrun_a"),
        "Trim PLTR -10% -> CASH-USD",
        AnalysisOperationKind::Branch,
        vec![
            ("PLTR", 0.27),
            ("NVDA", 0.30),
            ("MSFT", 0.25),
            ("VTI", 0.15),
            ("CASH-USD", 0.03),
        ],
        orig_shocks(),
        vec![],
        vec![
            ("PLTR", -0.06265287),
            ("NVDA", -0.06400000),
            ("MSFT", -0.03200000),
            ("VTI", -0.01643830),
            ("CASH-USD", 0.0),
        ],
        vec![
            ("SPY", -0.06850000),
            ("XLK", -0.05750000),
            ("SMH", -0.04103857),
            ("USDJPY", -0.00500000),
            ("TNX", -0.00305260),
        ],
        vec![
            ("SPY", -0.06850000),
            ("XLK", -0.05750000),
            ("SMH", -0.04103857),
            ("USDJPY", -0.00500000),
            ("TNX", -0.00305260),
        ],
    );

    let run_d = build(
        "anrun_d",
        Some("anrun_b"),
        "Trim PLTR -10% -> CASH-USD",
        AnalysisOperationKind::Branch,
        vec![
            ("PLTR", 0.27),
            ("NVDA", 0.30),
            ("MSFT", 0.25),
            ("VTI", 0.15),
            ("CASH-USD", 0.03),
        ],
        edited_shocks(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", -0.06131799),
            ("NVDA", -0.06716530),
            ("MSFT", -0.02935700),
            ("VTI", -0.01648350),
            ("CASH-USD", 0.0),
        ],
        vec![
            ("SPY", -0.06850000),
            ("XLK", -0.05750000),
            ("SMH", -0.04103857),
            ("USDJPY", -0.00247432),
            ("TNX", -0.00481090),
        ],
        vec![
            ("SPY", -0.06850000),
            ("XLK", -0.05750000),
            ("SMH", -0.04103857),
            ("USDJPY", -0.00247432),
            ("TNX", -0.00481090),
        ],
    );

    let run_e = build(
        "anrun_e",
        Some("anrun_a"),
        "Exit PLTR -> CASH-USD (Original Shocks)",
        AnalysisOperationKind::Branch,
        vec![
            ("NVDA", 0.30),
            ("MSFT", 0.25),
            ("VTI", 0.15),
            ("CASH-USD", 0.30),
        ],
        orig_shocks(),
        vec![],
        vec![
            // Include sub-cent 2e-8 drift on NVDA and VTI to prove noise never pollutes narrative!
            ("NVDA", -0.06400000 + 2.0e-8),
            ("MSFT", -0.03200000),
            ("VTI", -0.01643830 - 2.0e-8),
            ("CASH-USD", 0.0),
        ],
        vec![
            ("SPY", -0.04200000),
            ("XLK", -0.03400000),
            ("SMH", -0.02838570),
            ("USDJPY", -0.00500000),
            ("TNX", -0.00305260),
        ],
        vec![
            ("SPY", -0.04200000),
            ("XLK", -0.03400000),
            ("SMH", -0.02838570),
            ("USDJPY", -0.00500000),
            ("TNX", -0.00305260),
        ],
    );

    [run_a, run_b, run_c, run_d, run_e]
}

#[test]
fn repro_section1_full_exit_restore_and_self_compare_invariants() {
    let [run_a, _run_b, _run_c, _run_d, run_e] = make_synthetic_five_runs();

    // 1. A -> E (full exit of PLTR under IDENTICAL shocks):
    //    Allocation effect MUST be +6.96143 pp (+S$6,961.43), shock effect = 0, interaction = 0!
    //    Narrative MUST NOT blame/credit NVDA or VTI (zero displayed changes)!
    let cmp_ae = compute_ordered_comparison(&run_a, &run_e, &[], &CompareRequestOptions::default())
        .expect("A -> E comparison");
    let comp_ae = cmp_ae.comparability.as_ref().expect("comparability");
    assert!(
        (cmp_ae.headline_delta_reporting.unwrap() - 6961.43).abs() < 0.01,
        "A -> E delta expected +S$6,961.43, got {:?}",
        cmp_ae.headline_delta_reporting
    );
    assert!(
        (comp_ae.allocation_effect_pct.unwrap() - 0.0696143).abs() < 1e-6,
        "A -> E allocation expected +6.96143 pp, got {:?}",
        comp_ae.allocation_effect_pct
    );
    assert!(
        comp_ae.shock_effect_pct.unwrap_or(99.0).abs() < 1e-6,
        "A -> E shock effect MUST be 0 when shocks are identical, got {:?}",
        comp_ae.shock_effect_pct
    );
    assert!(
        comp_ae.interaction_residual_pct.unwrap_or(99.0).abs() < 1e-6,
        "A -> E interaction MUST be 0 when shocks are identical, got {:?}",
        comp_ae.interaction_residual_pct
    );
    assert!(
        !cmp_ae.summary_markdown.contains("Smaller losses on NVDA")
            && !cmp_ae
                .summary_markdown
                .contains("offset deeper losses on VTI"),
        "A -> E narrative must not name zero-change NVDA/VTI as drivers:\n{}",
        cmp_ae.summary_markdown
    );

    // 2. E -> A (restore PLTR under IDENTICAL shocks): exact sign reversal!
    let cmp_ea = compute_ordered_comparison(&run_e, &run_a, &[], &CompareRequestOptions::default())
        .expect("E -> A comparison");
    let comp_ea = cmp_ea.comparability.as_ref().expect("comparability");
    assert!(
        (comp_ea.allocation_effect_pct.unwrap() + 0.0696143).abs() < 1e-6,
        "E -> A allocation expected -6.96143 pp, got {:?}",
        comp_ea.allocation_effect_pct
    );
    assert!(
        comp_ea.shock_effect_pct.unwrap_or(99.0).abs() < 1e-6,
        "E -> A shock effect MUST be 0 when shocks are identical, got {:?}",
        comp_ea.shock_effect_pct
    );
    assert!(
        comp_ea.interaction_residual_pct.unwrap_or(99.0).abs() < 1e-6,
        "E -> A interaction MUST be 0 when shocks are identical, got {:?}",
        comp_ea.interaction_residual_pct
    );

    // 3. A vs A (self-compare): MUST NOT say "Only factor shocks changed"!
    let cmp_aa = compute_ordered_comparison(&run_a, &run_a, &[], &CompareRequestOptions::default())
        .expect("A -> A comparison");
    let comp_aa = cmp_aa.comparability.as_ref().expect("comparability");
    assert!(
        !comp_aa.only_shocks_changed,
        "Self-compare MUST set only_shocks_changed=false!"
    );
    assert!(
        !cmp_aa
            .summary_markdown
            .contains("Only factor shocks changed"),
        "Self-compare narrative must not say 'Only factor shocks changed':\n{}",
        cmp_aa.summary_markdown
    );
    assert!(cmp_aa.driver_differences.is_empty());
    assert!(cmp_aa.headline_delta_pct.unwrap().abs() < 1e-12);
}

#[test]
fn repro_section3_role_aware_currency_never_hijacked_by_fx_pair() {
    let known = vec!["PLTR".into(), "NVDA".into(), "MSFT".into(), "VTI".into()];
    // FX pair name in question + explicit keep display currency -> MUST NOT return Some("JPY")!
    let p1 = "How much of the change versus the original was due to USD/JPY? Keep the current display currency and all assumptions unchanged.";
    assert_eq!(
        extract_currency(p1),
        None,
        "extract_currency wrongly hijacked USD/JPY into display currency!"
    );
    let act1 = parse_analysis_prompt(p1, &known, None, None);
    assert_eq!(
        act1.presentation_currency, None,
        "USD/JPY factor question must not change presentation_currency: {:?}",
        act1
    );
    assert_eq!(act1.kind, AnalysisActionKind::ExplainResult);

    // Japanese FX pair name + keep display currency -> MUST NOT switch to JPY!
    let p2 = "ドル円の変化は損益改善にいくら寄与した？表示通貨は変えないで。";
    assert_eq!(
        extract_currency(p2),
        None,
        "extract_currency wrongly hijacked ドル円 into display currency!"
    );
    let act2 = parse_analysis_prompt(p2, &known, None, None);
    assert_eq!(act2.presentation_currency, None);

    // Shock edit mentioning USD/JPY -> MUST NOT switch display currency to JPY!
    let p3 = "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and add 50 bp to US 10Y yield. Rerun and lock both.";
    assert_eq!(
        extract_currency(p3),
        None,
        "Shock edit mentioning USD/JPY must not switch display currency!"
    );

    // Explicit display switch STILL works!
    assert_eq!(extract_currency("Show in yen"), Some("JPY".to_string()));
    assert_eq!(
        extract_currency("円建てで表示して"),
        Some("JPY".to_string())
    );
    assert_eq!(
        extract_currency("How much does the trim help in each case in SGD?"),
        Some("SGD".to_string())
    );
}

struct StubPhase76Transport {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl GeminiTransport for StubPhase76Transport {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> nami_core::errors::Result<GenerateContentResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // Privacy invariant: NEVER leak private holding names or monetary balances into Gemini
        assert!(
            !req.user_message.contains("PLTR"),
            "Holding ticker PLTR leaked to Gemini: {}",
            req.user_message
        );
        assert!(
            !req.user_message.contains("100,000"),
            "Balance leaked to Gemini: {}",
            req.user_message
        );
        assert!(!req.use_google_search, "Search must stay OFF");
        let body = json!({
            "observed_facts": ["Original pricing cutoff 2026-12-11, weekly factor bar 2026-12-07"],
            "calculated_values": ["USDJPY locked at -8% spot (ln 0.92)", "TNX locked at +30bp"],
            "model_judgments": ["Under higher US 10Y yields and stronger JPY, mega-cap tech multiple compression (XLK) may deepen slightly relative to the initial AI capex shock."],
            "issues": [{
                "code": "xlk_rates_coupling",
                "severity": "medium",
                "title": "XLK sensitivity under +30bp US 10Y",
                "detail": "When US 10Y shifts from -20bp to +30bp while USDJPY drops -8%, long-duration tech multiples often absorb additional pressure."
            }],
            "assumptions_to_retain": ["Locked USDJPY -8% spot", "Locked TNX +30bp"],
            "unresolved_questions": [],
            "has_defensible_alternative": true,
            "alternative_label": "Rates-coupled XLK alternative",
            "alternative_summary": "Deepen XLK slightly from -18% to -20% while keeping USDJPY and TNX strictly locked.",
            "proposed_factor_changes": [
                { "factor": "USDJPY", "proposed_shock": -0.02, "rationale": "Attempted lock violation must be rejected" },
                { "factor": "XLK", "proposed_shock": -0.20, "rationale": "Consistent with +50bp incremental US 10Y move" }
            ]
        });
        Ok(GenerateContentResponse {
            text: Some(body.to_string()),
            usage: UsageTokens {
                tokens_in: 820,
                tokens_out: 480,
                thinking: 120,
            },
            grounding_chunks: Vec::new(),
        })
    }

    async fn verify_ready(&self) -> nami_core::errors::Result<()> {
        Ok(())
    }
}

struct StubPhase76Market;

impl StubPhase76Market {
    fn base_px(t: &str) -> f64 {
        match t {
            "PLTR" => 72.5,
            "NVDA" => 138.2,
            "MSFT" => 442.1,
            "VTI" => 295.4,
            "SPY" => 604.0,
            "XLK" => 240.0,
            "USDJPY=X" => 161.5599976,
            "USDSGD=X" => 1.29760003,
            "^TNX" => 4.35,
            "^VIX" => 14.5,
            _ => 100.0,
        }
    }
}

#[async_trait]
impl MarketDataProvider for StubPhase76Market {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let end_d = end.unwrap_or_else(latest_market_date);
        let mon_end = end_d - ChronoDuration::days(end_d.weekday().num_days_from_monday() as i64);
        let weeks = lookback_weeks.unwrap_or(160).max(80);
        let start_d = start.unwrap_or(mon_end - ChronoDuration::weeks(weeks as i64));
        let mut dates = Vec::new();
        let mut cur =
            start_d - ChronoDuration::days(start_d.weekday().num_days_from_monday() as i64);
        while cur <= mon_end {
            dates.push(cur);
            cur += ChronoDuration::weeks(1);
        }
        let mut px: Vec<f64> = tickers.iter().map(|t| Self::base_px(t)).collect();
        let mut rows = Vec::with_capacity(dates.len());
        for step in 0..dates.len() {
            if step > 0 {
                let m = ((step as f64 * 0.73).sin()) * 0.02;
                for (i, tk) in tickers.iter().enumerate() {
                    let h = tk
                        .bytes()
                        .fold(17u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
                    let idio = (((step as u64).wrapping_mul(h) % 97) as f64 / 97.0 - 0.5) * 0.025;
                    px[i] = (px[i] * (1.0 + m + idio)).max(1.0);
                }
            }
            rows.push(px.clone());
        }
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        _start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let end_d = end.unwrap_or_else(latest_market_date);
        Ok(TimeSeriesMatrix {
            dates: vec![end_d],
            columns: tickers.to_vec(),
            rows: vec![tickers.iter().map(|t| Self::base_px(t)).collect()],
        })
    }
}

fn build_phase76_test_state(calls: Arc<AtomicUsize>) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 5.0,
        daily_llm_run_cap: 20,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };
    let market: Arc<dyn MarketDataProvider> = Arc::new(StubPhase76Market);
    let store = Arc::new(InMemoryFirestoreStore::new());
    let deps = Arc::new(ScenarioEngineDeps {
        config: cfg.clone(),
        market,
        warm_cache: Arc::new(WarmCache::with_stores(None, None)),
        scenario_cache: Arc::new(InMemoryCache::new()),
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });
    let transport: Arc<dyn GeminiTransport> = Arc::new(StubPhase76Transport { calls });
    let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
    let metrics_fetcher: MetricsFetcherFn = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));

    AppState {
        config: cfg,
        deps,
        store,
        gemini_transport: transport,
        auth_provider: None,
        gcs_bucket_ping,
        http_client: reqwest::Client::new(),
        llm_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
            max_requests: 500,
            window_secs: 60,
        })),
        unlock_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
            max_requests: 100,
            window_secs: 60,
        })),
        interest_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
            max_requests: 100,
            window_secs: 60,
        })),
        passcode_override: Some("phase76-admin-pass".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("/tmp")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
}

async fn seed_five_runs_in_store(
    state: &AppState,
) -> (AnalysisThreadRecord, [AnalysisRunRecord; 5]) {
    let mut runs = make_synthetic_five_runs();
    for r in &mut runs {
        r.owner_id = DEFAULT_ANALYSIS_OWNER.to_string();
        state.store.save_analysis_run(r).await.unwrap();
    }
    let thread = AnalysisThreadRecord {
        analysis_id: "an_p76_synth".to_string(),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        title: "AI Capex Unwind Matched Investigation".to_string(),
        version: 1,
        active_run_id: runs[1].run_id.clone(),
        active_chart_id: None,
        active_currency: "SGD".to_string(),
        language: "en".to_string(),
        run_ids: runs.iter().map(|r| r.run_id.clone()).collect(),
        turns: Vec::new(),
        comparisons: Vec::new(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    state
        .store
        .save_analysis_thread(&thread, None)
        .await
        .unwrap();
    (thread, runs)
}

fn all_24_permutations() -> Vec<[usize; 4]> {
    let mut out = Vec::with_capacity(24);
    for a in 0..4 {
        for b in 0..4 {
            if b == a {
                continue;
            }
            for c in 0..4 {
                if c == a || c == b {
                    continue;
                }
                let d = 6 - a - b - c;
                out.push([a, b, c, d]);
            }
        }
    }
    out
}

#[test]
fn section2_all_24_permutations_invariant_matrix_ranking_and_interaction() {
    let [run_a, run_b, run_c, run_d, _run_e] = make_synthetic_five_runs();
    let canonical = [run_a, run_b, run_c, run_d];
    let perms = all_24_permutations();
    assert_eq!(perms.len(), 24);

    let mut expected_rows_sig: Option<Vec<String>> = None;
    let mut expected_cols_sig: Option<Vec<String>> = None;

    for perm in perms {
        let input_runs: Vec<AnalysisRunRecord> =
            perm.iter().map(|&i| canonical[i].clone()).collect();
        let expected_order: Vec<String> = input_runs.iter().map(|r| r.run_id.clone()).collect();

        let cmp = compute_comparison_set(
            &input_runs,
            None,
            None,
            &CompareRequestOptions {
                display_currency: Some("SGD".to_string()),
                lang: "en".to_string(),
                ..Default::default()
            },
        )
        .expect("4-run matched comparison");

        // Click order preserved verbatim in `ordered_run_ids`
        assert_eq!(cmp.ordered_run_ids, expected_order);
        assert_eq!(cmp.comparison_mode, "matrix_2x2");

        // Matrix semantics are 100% permutation-invariant across all 24 orderings!
        let m = cmp.matrix.as_ref().expect("2x2 matched matrix");
        assert_eq!(m.rows.len(), 2);
        assert_eq!(m.cols.len(), 2);
        assert_eq!(m.missing_cells_count, 0);
        let rs: Vec<String> = m.rows.iter().map(|r| r.key.clone()).collect();
        let cs: Vec<String> = m.cols.iter().map(|c| c.key.clone()).collect();
        if let Some(ref er) = expected_rows_sig {
            assert_eq!(&rs, er, "Row axis order varied on perm {perm:?}");
        } else {
            expected_rows_sig = Some(rs);
        }
        if let Some(ref ec) = expected_cols_sig {
            assert_eq!(&cs, ec, "Col axis order varied on perm {perm:?}");
        } else {
            expected_cols_sig = Some(cs);
        }

        // Exact matched portfolio effects: +S$696.14 (original) & +S$681.31 (edited)
        assert_eq!(m.portfolio_effects_by_col.len(), 2);
        assert!(
            (m.portfolio_effects_by_col[0].delta_reporting.unwrap() - 696.143).abs() < 0.01,
            "Original-shocks trim effect expected +S$696.14, got {:?}",
            m.portfolio_effects_by_col[0].delta_reporting
        );
        assert!(
            (m.portfolio_effects_by_col[1].delta_reporting.unwrap() - 681.311).abs() < 0.01,
            "Edited-shocks trim effect expected +S$681.31, got {:?}",
            m.portfolio_effects_by_col[1].delta_reporting
        );

        // Exact matched shock effects: +S$91.57 (full) & +S$76.74 (trimmed)
        assert_eq!(m.shock_effects_by_row.len(), 2);
        assert!(
            (m.shock_effects_by_row[0].delta_reporting.unwrap() - 91.57).abs() < 0.01,
            "Full-book shock effect expected +S$91.57, got {:?}",
            m.shock_effects_by_row[0].delta_reporting
        );
        assert!(
            (m.shock_effects_by_row[1].delta_reporting.unwrap() - 76.738).abs() < 0.01,
            "Trimmed-book shock effect expected +S$76.74, got {:?}",
            m.shock_effects_by_row[1].delta_reporting
        );

        // Exact interaction: -S$14.83, combined D - A = +S$772.88, underlying PLTR contributions!
        let inter = m.interaction.as_ref().expect("interaction detail");
        assert!(
            (inter.delta_reporting.unwrap() + 14.832).abs() < 0.01,
            "Interaction expected -S$14.83, got {:?}",
            inter.delta_reporting
        );
        assert!(
            (inter.combined_reporting.unwrap() - 772.881).abs() < 0.01,
            "Combined D-A expected +S$772.88, got {:?}",
            inter.combined_reporting
        );
        assert_eq!(inter.key_ticker.as_deref(), Some("PLTR"));
        assert!((inter.key_ticker_col0_reporting.unwrap() + 6961.43).abs() < 0.05);
        assert!((inter.key_ticker_col1_reporting.unwrap() + 6813.11).abs() < 0.05);

        // Ranking is also permutation-invariant: D leads C by S$76.74!
        let rk = cmp.ranking.as_ref().expect("4-case ranking");
        assert_eq!(rk.winner_run_id, "anrun_d");
        assert_eq!(rk.runner_up_run_id.as_deref(), Some("anrun_c"));
        assert!((rk.lead_over_runner_up_reporting.unwrap() - 76.738).abs() < 0.01);

        // Both identically named trim branches get distinct captions!
        let lbl_c = cmp
            .runs
            .iter()
            .find(|r| r.run_id == "anrun_c")
            .unwrap()
            .branch_label
            .clone();
        let lbl_d = cmp
            .runs
            .iter()
            .find(|r| r.run_id == "anrun_d")
            .unwrap()
            .branch_label
            .clone();
        assert_ne!(
            lbl_c, lbl_d,
            "Equal-named trim branches MUST receive distinguishable captions"
        );
    }

    // Mixed A -> D comparison with C and B supplied uses EXACT 4-cell counterfactuals:
    // allocation = C - A, shock = B - A, interaction = (D - B) - (C - A), sum == D - A!
    let cmp_ad_exact = compute_comparison_set(
        &canonical,
        Some("anrun_a"),
        Some("anrun_d"),
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .expect("A -> D exact 4-cell");
    let comp_ad = cmp_ad_exact.comparability.as_ref().unwrap();
    let alloc = comp_ad.allocation_effect_pct.unwrap();
    let shock = comp_ad.shock_effect_pct.unwrap();
    let inter = comp_ad.interaction_residual_pct.unwrap();
    let total = cmp_ad_exact.headline_delta_pct.unwrap();
    assert!((alloc * 100_000.0 - 696.143).abs() < 0.01);
    assert!((shock * 100_000.0 - 91.570).abs() < 0.01);
    assert!((inter * 100_000.0 + 14.832).abs() < 0.01);
    assert!(
        ((alloc + shock + inter) - total).abs() < 1e-9,
        "4-cell effects must sum exactly to D - A"
    );
}

#[test]
fn section2_three_case_ranking_missing_cell_offer_ties_gains_and_confounding_checks() {
    let [run_a, run_b, run_c, _run_d, _run_e] = make_synthetic_five_runs();

    // 1. {A, B, C} ranking: C wins over B by S$604.57, active bridge pair = B -> C, BOTH differ!
    let cmp_abc_rank = compute_comparison_set(
        &[run_a.clone(), run_b.clone(), run_c.clone()],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            comparison_mode: Some("multi_case".to_string()),
            sort_metric: Some("smallest_loss".to_string()),
            ..Default::default()
        },
    )
    .expect("A, B, C ranking");
    let rk = cmp_abc_rank.ranking.as_ref().expect("ranking");
    assert_eq!(rk.winner_run_id, "anrun_c");
    assert_eq!(rk.runner_up_run_id.as_deref(), Some("anrun_b"));
    assert!(
        (rk.lead_over_runner_up_reporting.unwrap() - 604.573).abs() < 0.02,
        "C must lead B by S$604.57 (NOT S$696.14 vs A!), got {:?}",
        rk.lead_over_runner_up_reporting
    );
    assert_eq!(cmp_abc_rank.baseline_run_id.as_deref(), Some("anrun_b"));
    assert_eq!(cmp_abc_rank.target_run_id.as_deref(), Some("anrun_c"));
    assert!(
        rk.winner_vs_runner_up_diff_summary.contains("Both")
            || rk.winner_vs_runner_up_diff_summary.contains("both"),
        "Must explain both allocation and assumptions differ: {}",
        rk.winner_vs_runner_up_diff_summary
    );

    // 2. {A, B, C} matrix mode: offers exact missing cell D with parent B, portfolio C, locks kept, $0!
    let cmp_abc_mat = compute_comparison_set(
        &[run_a.clone(), run_b.clone(), run_c.clone()],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .expect("A, B, C matrix");
    let m = cmp_abc_mat.matrix.as_ref().expect("partial 2x2 matrix");
    assert_eq!(m.missing_cells_count, 1);
    assert!(m.portfolio_effects_by_col[0].available);
    assert!(!m.portfolio_effects_by_col[1].available);
    assert_eq!(cmp_abc_mat.missing_case_offers.len(), 1);
    let offer = &cmp_abc_mat.missing_case_offers[0];
    assert_eq!(offer.parent_run_id, "anrun_b");
    assert_eq!(offer.portfolio_source_run_id, "anrun_c");
    assert!(offer.preserved_locks.contains(&"USDJPY".to_string()));
    assert!(offer.preserved_locks.contains(&"TNX".to_string()));
    assert_eq!(offer.estimated_cost_usd, 0.0);

    // 3. Ties & positive gains
    let mut gain1 = run_a.clone();
    gain1.run_id = "anrun_g1".into();
    gain1.branch_label = "Rally Case 1".into();
    gain1.payload["portfolio_pnl"]["total_pnl"] = json!(0.045);
    let mut gain2 = gain1.clone();
    gain2.run_id = "anrun_g2".into();
    gain2.branch_label = "Rally Case 2".into();
    let cmp_tie = compute_comparison_set(
        &[gain1, gain2, run_a.clone()],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            comparison_mode: Some("multi_case".to_string()),
            sort_metric: Some("signed_pnl".to_string()),
            ..Default::default()
        },
    )
    .expect("tie + gain ranking");
    let rkt = cmp_tie.ranking.as_ref().unwrap();
    assert!(rkt.has_tie_for_first);
    assert_eq!(rkt.tied_winner_ids.len(), 2);

    // 4. Lock-only difference vs economic shock change & confounding date/NAV warnings
    let mut lock_only = run_a.clone();
    lock_only.run_id = "anrun_lock_only".into();
    lock_only.locked_factors = vec!["USDJPY".to_string()];
    let cmp_lock =
        compute_ordered_comparison(&run_a, &lock_only, &[], &CompareRequestOptions::default())
            .expect("lock-only compare");
    let comp_lock = cmp_lock.comparability.as_ref().unwrap();
    assert!(
        comp_lock.same_shocks,
        "Lock-only change is NOT an economic shock change"
    );
    assert!(!comp_lock.lock_only_differences.is_empty());

    let mut conf = run_b.clone();
    conf.run_id = "anrun_conf".into();
    conf.effective_pricing_date = Some("2026-12-10".to_string());
    conf.nav_reporting = Some(125_000.0);
    conf.data_complete = Some(false);
    let cmp_conf = compute_comparison_set(
        &[run_a, conf, run_c],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .expect("confounded compare");
    let m_conf = cmp_conf.matrix.as_ref().unwrap();
    assert!(
        !m_conf.confounding_warnings.is_empty() || !m_conf.comparability_warnings.is_empty(),
        "Different dates / NAV / partial coverage must emit confounding warnings"
    );
}

#[tokio::test]
async fn section3_bilingual_en_ja_currency_preservation_factor_delta_and_paraphrases() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase76_test_state(calls.clone());
    let (thread, [run_a, run_b, _run_c, _run_d, run_e]) = seed_five_runs_in_store(&state).await;

    // 1. EN USD/JPY contribution question with explicit reporting_currency=SGD:
    //    MUST NOT switch to JPY, MUST NOT trigger currency conflict, MUST create 0 runs,
    //    MUST answer +S$267.40 USD/JPY, -S$175.83 US 10Y, net +S$91.57!
    let usdjpy_en = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "How much of the change versus the original was due to USD/JPY? Keep the current display currency and all assumptions unchanged.".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_b.run_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("EN USD/JPY explain");
    assert_eq!(
        usdjpy_en.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert!(usdjpy_en.clarification.is_none(), "No false JPY conflict!");
    assert_eq!(usdjpy_en.reporting_currency.as_deref(), Some("SGD"));
    assert!(
        usdjpy_en.answer_markdown.contains("+S$267.40"),
        "Expected +S$267.40 in answer:\n{}",
        usdjpy_en.answer_markdown
    );
    assert!(
        usdjpy_en.answer_markdown.contains("-S$175.83"),
        "Expected -S$175.83 US 10Y offset:\n{}",
        usdjpy_en.answer_markdown
    );
    assert!(
        usdjpy_en.answer_markdown.contains("+S$91.57"),
        "Expected +S$91.57 net total:\n{}",
        usdjpy_en.answer_markdown
    );
    assert!(
        usdjpy_en.answer_markdown.contains("Shapley"),
        "Conditional Shapley should remain available separately:\n{}",
        usdjpy_en.answer_markdown
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 2. JA USD/JPY contribution question: stays SGD, zero English "of NAV" leakage!
    let usdjpy_ja = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "ドル円の変化は損益改善にいくら寄与した？表示通貨は変えないで。".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_b.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("JA USD/JPY explain");
    assert!(usdjpy_ja.clarification.is_none());
    assert_eq!(usdjpy_ja.reporting_currency.as_deref(), Some("SGD"));
    assert!(usdjpy_ja.answer_markdown.contains("+S$267.40"));
    assert!(!usdjpy_ja.answer_markdown.contains("of NAV"));

    // 3. EN 4-case matched prompt ("Use the four existing runs only") MUST exclude E and create 0 runs!
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&thread.analysis_id))
        .await
        .unwrap()
        .len();
    let mat_en = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Compare the PLTR trim with keeping the full position under each set of shocks. How much does the trim help in each case in SGD? Use the four existing runs only.".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("EN 4-case matched");
    assert_eq!(
        mat_en.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&thread.analysis_id))
            .await
            .unwrap()
            .len(),
        runs_before,
        "Read-only matched comparison must create 0 runs"
    );
    let cmp_en = mat_en.comparison.as_ref().expect("4-case comparison");
    assert_eq!(cmp_en.ordered_run_ids.len(), 4);
    assert!(!cmp_en.ordered_run_ids.contains(&run_e.run_id));
    assert!(mat_en.answer_markdown.contains("S$696.14"));
    assert!(mat_en.answer_markdown.contains("S$681.31"));
    assert!(mat_en.answer_markdown.contains("S$14.83"));
    assert!(mat_en.answer_markdown.contains("S$772.88"));

    // 4. JA 4-case matched prompt ("既存の4ケースだけを使って") -> 0 runs, exact figures!
    let mat_ja = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "PLTRを保有分の10％だけ減らすと、元の前提と変更後の前提で損失はそれぞれいくら減る？既存の4ケースだけを使って。".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("JA 4-case matched");
    assert_eq!(
        mat_ja.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert!(mat_ja.answer_markdown.contains("S$696.14"));
    assert!(mat_ja.answer_markdown.contains("S$681.31"));
    assert!(mat_ja.answer_markdown.contains("S$14.83"));

    // 5. JA ranking prompt after language switch + unseen EN paraphrases
    let rk_ja = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "損失が一番小さいケースと2番目の差は？".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            selection_context: Some(SelectionContext {
                comparison_id: cmp_en.comparison_id.clone(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("JA ranking");
    assert!(rk_ja.answer_markdown.contains("S$76.74"));

    let why_inter = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Why is the trim less effective here?".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            selection_context: Some(SelectionContext {
                comparison_id: cmp_en.comparison_id.clone(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("Interaction drilldown");
    assert!(why_inter.answer_markdown.contains("S$14.83"));
    assert!(why_inter.answer_markdown.contains("PLTR"));

    // 6. Explicit "Show in yen" converts the persisted 4-case comparison to JPY cleanly!
    let in_yen = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show in yen".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            selection_context: Some(SelectionContext {
                comparison_id: cmp_en.comparison_id.clone(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("Switch comparison to JPY");
    assert_eq!(in_yen.reporting_currency.as_deref(), Some("JPY"));
    let cmp_jpy = in_yen.comparison.as_ref().expect("4-case JPY comparison");
    assert_eq!(cmp_jpy.reporting_currency, "JPY");
    assert_eq!(cmp_jpy.ordered_run_ids.len(), 4);
    assert!(cmp_jpy.summary_markdown.contains("¥"));

    // 7. Quote-first Gemini challenge on smaller benefit under edited shocks:
    //    $0, 0 model calls, identifies edited-shocks run, keeps both locks, original cutoff!
    let quote_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Ask Gemini whether the smaller benefit under the edited shocks is plausible. Keep both locks, use the original cutoff and show the quote first.".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_a.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("Quote-first Gemini");
    assert_eq!(quote_resp.action.kind, AnalysisActionKind::QuoteReviewCost);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Quote-first MUST make 0 LLM calls"
    );
    assert!(quote_resp.cost_quote.is_some());
    assert!(
        quote_resp.answer_markdown.contains("USDJPY") && quote_resp.answer_markdown.contains("TNX")
    );
    assert!(quote_resp.answer_markdown.contains("2026-12-11"));
    assert!(quote_resp.answer_markdown.contains("OFF"));

    // Verify redacted context strips holding tickers from focus note
    let diags = run_deterministic_diagnostics(&run_b);
    let rctx = build_redacted_review_context(
        &run_b,
        Some("Check whether PLTR benefit at S$100,000 holds"),
        &diags,
    );
    assert!(!rctx.sanitized_focus.contains("PLTR"));
    assert!(!rctx.sanitized_focus.contains("100,000"));
}

async fn mint_oauth_token(app: &axum::Router) -> String {
    let unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "nami-test.example.org")
                .header("origin", "https://nami-test.example.org")
                .body(Body::from(
                    json!({"passcode": "phase76-admin-pass"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unlock.status(), StatusCode::OK);
    let _cookie = unlock
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/register")
                .header(header::HOST, "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_name": "Phase76 Test MCP Client",
                        "redirect_uris": ["https://client.example/cb"],
                        "grant_types": ["authorization_code", "refresh_token"],
                        "response_types": ["code"],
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
    let client_id = reg_json["client_id"].as_str().unwrap();

    let verifier = "phase76-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun&state=st76&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
                ))
                .header(header::HOST, "nami-test.example.org")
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
        .expect("csrf_token");

    let form = format!(
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun&state=st76&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase76-admin-pass&decision=approve"
    );
    let auth_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(header::HOST, "nami-test.example.org")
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
        .unwrap();
    let code = loc
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();

    let tok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header(header::HOST, "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tok_resp.status(), StatusCode::OK);
    let tok_json: Value =
        serde_json::from_slice(&to_bytes(tok_resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    tok_json["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn section4_and_5_persisted_views_stale_member_mcp_old_and_new_clients_complete_cell_and_review(
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase76_test_state(calls.clone());
    let (thread, [run_a, run_b, run_c, run_d, run_e]) = seed_five_runs_in_store(&state).await;
    let store_ref = state.store.clone();
    let app = build_router(state.clone());

    // 0. Auth boundaries: unauth /mcp -> 401, visitor /api/analysis/compare -> 403
    let unauth_mcp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_mcp.status(), StatusCode::UNAUTHORIZED);

    let unauth_cmp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/compare")
                .header(header::CONTENT_TYPE, "application/json")
                .header("origin", "http://localhost:8000")
                .body(Body::from(
                    json!({"run_ids": ["anrun_a", "anrun_b"]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_cmp.status(), StatusCode::FORBIDDEN);

    let token = mint_oauth_token(&app).await;
    let mcp_call = |id: u64, method: &str, params: Value| {
        let app_c = app.clone();
        let tok = token.clone();
        let method_owned = method.to_string();
        async move {
            let resp = app_c
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/mcp")
                        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"jsonrpc":"2.0","id":id,"method":method_owned,"params":params})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };

    // 1. Fresh discovery: tools/list advertises full Phase 76 compare_analyses schema & diagnostics
    let tl = mcp_call(1, "tools/list", json!({})).await;
    let tools = tl["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 45);
    let cmp_tool = tools
        .iter()
        .find(|t| t["name"] == "compare_analyses")
        .expect("compare_analyses tool");
    let props = cmp_tool["inputSchema"]["properties"].as_object().unwrap();
    for required_prop in [
        "comparison_id",
        "baseline_run_id",
        "target_run_id",
        "run_ids",
        "group_by",
        "top_n",
        "swap",
        "comparison_mode",
        "sort_metric",
        "asks_why_interaction",
    ] {
        assert!(
            props.contains_key(required_prop),
            "Missing schema prop {required_prop}"
        );
    }

    let diag = mcp_call(
        2,
        "tools/call",
        json!({"name": "get_analysis", "arguments": {"action": "diagnostics"}}),
    )
    .await;
    let ds = &diag["result"]["structuredContent"];
    assert_eq!(ds["catalog_version"], ANALYSIS_CATALOG_VERSION);
    assert_eq!(ds["resource_version"], ANALYSIS_WIDGET_RESOURCE_VERSION);
    assert_eq!(ds["capabilities"]["matched_2x2_matrix"], true);
    assert_eq!(ds["capabilities"]["complete_matrix_cell"], true);

    // 2. Older 4-parameter MCP client calling compare_analyses with ONLY run_ids + reporting_currency + language
    //    MUST STILL receive the full 2x2 matrix, ranking, interaction (-S$14.83), and persisted comparison_id!
    let old_client = mcp_call(
        3,
        "tools/call",
        json!({
            "name": "compare_analyses",
            "arguments": {
                "run_ids": [run_d.run_id, run_b.run_id, run_c.run_id, run_a.run_id],
                "analysis_id": thread.analysis_id,
                "reporting_currency": "SGD",
                "language": "en"
            }
        }),
    )
    .await;
    let old_sc = &old_client["result"]["structuredContent"];
    assert_eq!(old_sc["comparison_mode"], "matrix_2x2");
    assert_eq!(old_sc["ordered_run_ids"].as_array().unwrap().len(), 4);
    assert!(
        old_sc["matrix"]["interaction"]["delta_reporting"]
            .as_f64()
            .unwrap()
            < -14.8
    );
    let saved_cmp_id = old_sc["comparison_id"].as_str().unwrap().to_string();

    // 3. Reopening persisted comparison_id AFTER E exists in the thread MUST NOT absorb E!
    let reopened = mcp_call(
        4,
        "tools/call",
        json!({
            "name": "compare_analyses",
            "arguments": {
                "comparison_id": saved_cmp_id,
                "analysis_id": thread.analysis_id
            }
        }),
    )
    .await;
    let re_sc = &reopened["result"]["structuredContent"];
    let re_ids: Vec<&str> = re_sc["ordered_run_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(re_ids.len(), 4);
    assert!(
        !re_ids.contains(&run_e.run_id.as_str()),
        "Newer branch E must NEVER join saved comparison!"
    );

    // 4. Stale/expired run in saved comparison is reported honestly without substituting E!
    store_ref
        .delete_analysis_run(DEFAULT_ANALYSIS_OWNER, &run_d.run_id)
        .await
        .unwrap();
    state
        .analysis_review_cache
        .evict_run(DEFAULT_ANALYSIS_OWNER, &run_d.run_id);
    let stale_reopen = mcp_call(
        5,
        "tools/call",
        json!({
            "name": "compare_analyses",
            "arguments": {
                "comparison_id": saved_cmp_id,
                "analysis_id": thread.analysis_id
            }
        }),
    )
    .await;
    let st_sc = &stale_reopen["result"]["structuredContent"];
    assert_eq!(st_sc["ordered_run_ids"].as_array().unwrap().len(), 3);
    assert!(st_sc["stale_or_missing_run_ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some(run_d.run_id.as_str())));
    assert!(!st_sc["ordered_run_ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some(run_e.run_id.as_str())));

    // 5. Explicit idempotent complete_matrix_cell via service & MCP creates single missing D (retry dedups!)
    let mut b_live = run_b.clone();
    b_live.requested_as_of_date = Some(
        NaiveDate::from_ymd_opt(2026, 12, 11)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string(),
    );
    let first_d = complete_matrix_cell_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        &b_live,
        &run_c,
        Some("req_p76_cell_d"),
        None,
        "en",
    )
    .await
    .expect("complete missing cell D");
    assert!(!first_d.idempotent_hit);
    assert_eq!(
        first_d.child.locked_factors,
        vec!["USDJPY".to_string(), "TNX".to_string()]
    );
    assert!((first_d.child.holdings_weights["PLTR"] - 0.27).abs() < 1e-9);
    assert!((first_d.child.holdings_weights["CASH-USD"] - 0.03).abs() < 1e-9);

    let retry_d = complete_matrix_cell_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        &b_live,
        &run_c,
        Some("req_p76_cell_d"),
        None,
        "en",
    )
    .await
    .expect("idempotent retry");
    assert!(retry_d.idempotent_hit);
    assert_eq!(retry_d.child.run_id, first_d.child.run_id);

    // 6. review_analysis (mode="estimate") honors extra locked_factors at $0, then mocked review_and_rerun creates new labeled branch without touching original grid!
    let rev_quote = mcp_call(
        6,
        "tools/call",
        json!({
            "name": "review_analysis",
            "arguments": {
                "run_id": run_b.run_id,
                "mode": "estimate",
                "locked_factors": ["SMH"],
                "language": "en"
            }
        }),
    )
    .await;
    let rq_sc = &rev_quote["result"]["structuredContent"];
    let plocks: Vec<&str> = rq_sc["preserved_locks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(plocks.contains(&"USDJPY") && plocks.contains(&"TNX") && plocks.contains(&"SMH"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let rr = mcp_call(
        7,
        "tools/call",
        json!({
            "name": "rerun_analysis",
            "arguments": {
                "run_id": run_b.run_id,
                "mode": "review_and_rerun",
                "focus_note": "Challenge whether the smaller trim benefit under edited shocks is plausible",
                "locked_factors": ["USDJPY", "TNX"],
                "max_approved_cost_usd": 0.20,
                "reporting_currency": "SGD",
                "language": "en"
            }
        }),
    )
    .await;
    let rr_sc = &rr["result"]["structuredContent"];
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(rr_sc["child_run_id"].as_str().is_some());
    assert_eq!(rr_sc["comparison"]["reporting_currency"], "SGD");
}
