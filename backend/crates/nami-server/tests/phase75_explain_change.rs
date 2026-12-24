//! Phase 75: "Why did my result change?" End-to-End Regression & Parity Suite.
//!
//! Covers:
//! 1. Exact frozen numerical target (Section 1):
//!    - Curated AI Capex Unwind, SGD 100,000, PLTR 30% / NVDA 30% / MSFT 25% / VTI 15%,
//!      pinned 2026-12-11 close & FX (USD/JPY 161.5599976, USD/SGD 1.29760003 -> 124.506777 JPY/SGD),
//!      factor bar 2026-12-07, 4W horizon.
//!    - Step A -> Step B -> Step C (JA JPY switch) -> Step D (EN & JA B − A ranked Top-3 + Other in SGD):
//!      Loss narrowed by S$91.57, from S$18,205.26 to S$18,113.69 (+0.091570 pp of NAV);
//!      ranked deltas: NVDA -S$316.53 (contrarian offset), MSFT +S$264.30, PLTR +S$148.32, Other -S$4.52 (VTI);
//!      direct factors: USD/JPY +S$267.40, US 10Y -S$175.83; both sum independently to +S$91.57.
//!    - Contrarian NVDA click drill-down ("Why did NVDA get worse while the whole book improved?").
//! 2. Full live-engine bidirectional workflow (Web HTTP + Authenticated OAuth 2.1 Streamable HTTP `/mcp`):
//!    - Step A–D, JA Top-2 + Other in SGD (zero identity FX note), JA Explain Change,
//!    - Single-turn explicit USD cash (`CASH-USD`) hypothetical + non-USD cash fail-closed + ambiguous
//!      "Trim PLTR by 10" retaining context across clarification,
//!    - Explicit text-vs-argument currency disagreement clarification (0 new runs),
//!    - Free presentation actions (`Show in yen`, `swap cases`, `expand Other`, `show the original again`),
//!    - Quote-first Gemini challenge -> mocked review -> child C rerun -> A vs B, B vs C, A vs C.
//! 3. Comparison engine invariants & edge cases:
//!    - Self-compare = 0, reversed sign flip, near-zero net with huge offsets, added/exited holdings,
//!      differing NAV size-vs-return bridge, allocation-vs-shock bridge, missing FX.
//! 4. MCP schema & diagnostics parity:
//!    - `initialize`, `tools/list`, `get_analysis(action="diagnostics")` (`catalog_version`, `engine_version`,
//!      `build_revision`, `resource_version`, `schema_fingerprint`, `interactive_tool_schemas`, `capabilities`),
//!      strict `selection_context` validation, legacy `selected_cell`/`selected_id` compat,
//!      `compare_analyses` missing-ID fail-closed, `ui://nami/analysis-chart.html` metadata, flag-off denial.
//! 5. Phase 74 retention: US Rates cell (1, 4) read-only explain, 5x5 AI Capex heatmap 25-cell engine parity.
//! 6. 24 unseen EN/JA paraphrase & full-width numeral routing checks + latency budget verification.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use base64::Engine;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartType, AnalysisKind, AnalysisOperationKind, AnalysisRunRecord,
    AnalysisThreadRecord, SelectionContext, ANALYSIS_CATALOG_VERSION,
    ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::errors::Result;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::portfolio::{Portfolio, CASH_USD_TICKER};
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_core::NAMI_ENGINE_VERSION;
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{
    evaluate_shocks_for_portfolio, PredictiveRefreshSingleFlight, ScenarioEngineDeps,
    ScenarioSingleFlight,
};
use nami_server::analysis_compare::{compute_ordered_comparison, CompareRequestOptions};
use nami_server::analysis_nl::parse_analysis_prompt;
use nami_server::analysis_service::{
    ask_analysis, create_analysis_run, preset_stress_shocks, resolve_dated_fx_snapshot,
    AskAnalysisInput, CreateAnalysisRunInput, DEFAULT_ANALYSIS_OWNER,
};
use nami_server::build_router;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

/// Deterministic multi-currency market fixture pinned to exact 2026-12-11 FX rates:
/// USD/JPY = 161.5599976, USD/SGD = 1.29760003 -> 124.5067769... JPY/SGD.
struct FrozenPhase75Market;

impl FrozenPhase75Market {
    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "PLTR" => 72.50,
            "NVDA" => 138.20,
            "MSFT" => 442.10,
            "VTI" => 295.40,
            "AAPL" => 246.80,
            "GOOG" => 191.30,
            "AMZN" => 227.50,
            "SPY" => 604.00,
            "ACWI" => 121.00,
            "EFA" => 81.50,
            "EWJ" => 71.20,
            "XLK" => 240.00,
            "SHY" => 82.10,
            "GLD" => 245.00,
            "^VIX" => 14.5,
            "^VIX3M" => 16.2,
            "^TNX" => 4.35,
            "USDJPY=X" => 161.5599976,
            "JPYUSD=X" => 1.0 / 161.5599976,
            "USDSGD=X" => 1.29760003,
            "USDHKD=X" => 7.775,
            "EURUSD=X" => 1.052,
            "GBPUSD=X" => 1.268,
            "USDCAD=X" => 1.418,
            "AUDUSD=X" => 0.638,
            "USDCHF=X" => 0.889,
            _ => 100.0,
        }
    }

    fn seed(ticker: &str) -> u64 {
        let mut h: u64 = 14695981039346656037;
        for b in ticker.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        h
    }

    fn splitmix(mut x: u64) -> f64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
        x = x ^ (x >> 31);
        (x as f64) / (u64::MAX as f64)
    }

    fn step_ret(ticker: &str, step: usize) -> f64 {
        let mkt =
            (Self::splitmix(777_u64.wrapping_add((step as u64).wrapping_mul(131))) - 0.5) * 0.045;
        let tech =
            (Self::splitmix(919_u64.wrapping_add((step as u64).wrapping_mul(257))) - 0.5) * 0.040;
        let fx =
            (Self::splitmix(313_u64.wrapping_add((step as u64).wrapping_mul(521))) - 0.5) * 0.025;
        let rates =
            (Self::splitmix(557_u64.wrapping_add((step as u64).wrapping_mul(389))) - 0.5) * 0.020;
        let idio = (Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(977).wrapping_add(19)),
        ) - 0.5)
            * 0.030;
        match ticker {
            "PLTR" => 1.90 * mkt + 1.70 * tech - 0.55 * fx + 0.35 * rates + idio * 1.95,
            "NVDA" => 1.50 * mkt + 1.30 * tech + 0.65 * fx - 0.60 * rates + idio * 1.10,
            "MSFT" => 0.95 * mkt + 0.55 * tech - 0.45 * fx + 0.25 * rates + idio * 0.55,
            "VTI" | "SPY" | "ACWI" => 1.00 * mkt + idio * 0.18,
            "XLK" => 1.15 * mkt + 1.05 * tech + idio * 0.35,
            "USDJPY=X" | "JPYUSD=X" => 0.25 * mkt + 1.00 * fx + idio * 0.20,
            "EWJ" => 0.80 * mkt + 0.45 * fx + idio * 0.40,
            "SHY" => -0.05 * mkt - 0.30 * rates + idio * 0.05,
            "^VIX" | "^VIX3M" => -2.2 * mkt + idio * 0.6,
            "^TNX" => 0.35 * mkt + 1.00 * rates + idio * 0.3,
            "USDSGD=X" | "USDHKD=X" | "EURUSD=X" | "GBPUSD=X" | "USDCAD=X" | "AUDUSD=X"
            | "USDCHF=X" => idio * 0.04,
            _ => 0.85 * mkt + idio * 0.55,
        }
    }
}

#[async_trait]
impl MarketDataProvider for FrozenPhase75Market {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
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
        let mut px: Vec<f64> = tickers.iter().map(|t| Self::base_price(t)).collect();
        let mut rows = Vec::with_capacity(dates.len());
        for (step, _) in dates.iter().enumerate() {
            if step > 0 {
                for (i, tk) in tickers.iter().enumerate() {
                    let r = Self::step_ret(tk, step);
                    px[i] = (px[i] * (1.0 + r)).max(0.5);
                }
            }
            rows.push(px.clone());
        }
        if let Some(last) = rows.last_mut() {
            for (i, tk) in tickers.iter().enumerate() {
                if tk.ends_with("=X") {
                    last[i] = Self::base_price(tk);
                }
            }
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
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        let end_d = end.unwrap_or_else(latest_market_date);
        let start_d =
            start.unwrap_or(end_d - ChronoDuration::days(lookback_days.unwrap_or(30) as i64));
        let mut dates = Vec::new();
        let mut cur = start_d;
        while cur <= end_d {
            if cur.weekday().num_days_from_monday() < 5 {
                dates.push(cur);
            }
            cur += ChronoDuration::days(1);
        }
        if dates.is_empty() {
            dates.push(end_d);
        }
        let rows: Vec<Vec<f64>> = dates
            .iter()
            .map(|_| tickers.iter().map(|t| Self::base_price(t)).collect())
            .collect();
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }
}

struct MockGeminiReviewTransport {
    calls: Arc<AtomicUsize>,
    payload: String,
}

#[async_trait]
impl GeminiTransport for MockGeminiReviewTransport {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.generate_content_single_attempt(req).await
    }

    async fn generate_content_single_attempt(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(GenerateContentResponse {
            text: Some(self.payload.clone()),
            usage: UsageTokens {
                tokens_in: 1_150,
                tokens_out: 340,
                thinking: 120,
            },
            grounding_chunks: Vec::new(),
            ..Default::default()
        })
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

fn build_test_state(
    interactive_enabled: bool,
    gemini_calls: Arc<AtomicUsize>,
    review_json: Option<String>,
) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: interactive_enabled,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 2.00,
        daily_llm_run_cap: 60,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };

    let market: Arc<dyn MarketDataProvider> = Arc::new(FrozenPhase75Market);
    let default_review = json!({
        "observed_facts": [
            "USDJPY shock is locked at -8.0% level (ln 0.92) and TNX is locked at +30 bp as of 2026-12-11."
        ],
        "calculated_values": [
            "Unlocked equity tech factor XLK sits at -18.0% while SPY sits at -10.0%."
        ],
        "model_judgments": [
            "With US 10Y yields +30 bp alongside a sharp yen rally, long-duration tech multiples face deeper compression."
        ],
        "issues": [
            {
                "code": "RATE_TECH_COUPLING",
                "severity": "medium",
                "title": "Higher US 10Y yields amplify long-duration tech drawdown",
                "detail": "Deepening unlocked XLK from -18% to -21% aligns tech duration sensitivity with the locked +30 bp TNX shock while keeping USDJPY and TNX untouched.",
                "evidence_ref": "pinned_factor_covariance",
                "uncertainty": "Moderate"
            }
        ],
        "assumptions_to_retain": ["USDJPY", "TNX", "SPY"],
        "uncertainty_notes": ["Bounded statistical review."],
        "unresolved_questions": [],
        "has_defensible_alternative": true,
        "no_alternative_reason": null,
        "alternative_label": "Rate-Consistent Tech Multiple Compression",
        "alternative_summary": "Deepens unlocked XLK to -21% to reflect locked +30 bp TNX shock while preserving all user locks.",
        "proposed_factor_changes": [
            {
                "factor": "XLK",
                "proposed_shock": -0.21,
                "rationale": "Reflects duration sensitivity under locked +30 bp US 10Y shock."
            }
        ]
    })
    .to_string();

    let gemini: Arc<dyn GeminiTransport> = Arc::new(MockGeminiReviewTransport {
        calls: gemini_calls,
        payload: review_json.unwrap_or(default_review),
    });
    let store = Arc::new(InMemoryFirestoreStore::new());
    let deps = Arc::new(ScenarioEngineDeps {
        config: cfg.clone(),
        market,
        warm_cache: Arc::new(WarmCache::with_stores(None, None)),
        scenario_cache: Arc::new(InMemoryCache::new()),
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });
    let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
    let metrics_fetcher: MetricsFetcherFn = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));

    AppState {
        config: cfg,
        deps,
        store,
        gemini_transport: gemini,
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
        passcode_override: Some("phase75-test-passcode".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("/tmp")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
}

fn synthetic_4name_holdings() -> IndexMap<String, f64> {
    let mut h = IndexMap::new();
    h.insert("PLTR".to_string(), 0.30);
    h.insert("NVDA".to_string(), 0.30);
    h.insert("MSFT".to_string(), 0.25);
    h.insert("VTI".to_string(), 0.15);
    h
}

/// Build the exact Section 1 frozen numerical fixture runs A & B (SGD 100,000 NAV,
/// 2026-12-11 close & dated FX 161.5599976 / 1.29760003 = 124.506777 JPY/SGD, factor 2026-12-07, 4W).
async fn seed_section1_frozen_runs(
    state: &AppState,
) -> (AnalysisThreadRecord, AnalysisRunRecord, AnalysisRunRecord) {
    let d11 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let (fx_tbl, fx_snap, _) = resolve_dated_fx_snapshot(state, "SGD", Some(d11), None, None).await;
    let (_, _, shocks_a) = preset_stress_shocks("ai_capex_unwind").unwrap();
    let mut shocks_b = shocks_a.clone();
    shocks_b.insert("USDJPY".to_string(), (0.92_f64).ln());
    shocks_b.insert("TNX".to_string(), 0.0030);

    let weights = synthetic_4name_holdings();
    let analysis_id = "an_p75_frozen_s1".to_string();
    let run_a_id = "anrun_p75_frozen_a".to_string();
    let run_b_id = "anrun_p75_frozen_b".to_string();

    // Exact Section 1 frozen numbers on SGD 100,000 NAV:
    // Case A total: -18,205.26 SGD (-0.1820526)
    // Case B total: -18,113.69 SGD (-0.1811369)
    // Delta (B - A): +91.57 SGD (+0.00091570 = +0.091570 pp)
    // Holdings deltas:
    //   NVDA: -316.53 SGD (-0.0031653) — largest loss in B AND worsened (contrarian offset!)
    //   MSFT: +264.30 SGD (+0.0026430)
    //   PLTR: +148.32 SGD (+0.0014832)
    //   VTI:  -4.52   SGD (-0.0000452)
    //   Sum = -316.53 + 264.30 + 148.32 - 4.52 = +91.57 SGD EXACTLY!
    // Direct factor deltas:
    //   USDJPY: +267.40 SGD (+0.0026740)
    //   TNX:    -175.83 SGD (-0.0017583)
    //   Sum = +267.40 - 175.83 = +91.57 SGD EXACTLY!
    let payload_a = json!({
        "portfolio_pnl": {
            "total_pnl": -0.1820526,
            "by_ticker_total": {
                "NVDA": -0.0680000,
                "PLTR": -0.0590000,
                "MSFT": -0.0365000,
                "VTI":  -0.0185526
            },
            "by_factor_naive": {
                "SPY":    -0.0420000,
                "XLK":    -0.0620000,
                "MTUM":   -0.0390000,
                "XLC":    -0.0160000,
                "ACWI":   -0.0130000,
                "TNX":     0.0070332,
                "USDJPY":  0.0085680,
                "VIX":    -0.0256538
            },
            "by_factor_conditional_shapley": {
                "SPY":    -0.0410000,
                "XLK":    -0.0615000,
                "MTUM":   -0.0385000,
                "XLC":    -0.0165000,
                "ACWI":   -0.0135000,
                "TNX":     0.0068000,
                "USDJPY":  0.0081000,
                "VIX":    -0.0259526
            }
        },
        "ticker_betas_rel": {
            "NVDA": { "USDJPY": 0.040, "TNX": -1.780 },
            "MSFT": { "USDJPY": -0.120, "TNX": 0.650 },
            "PLTR": { "USDJPY": -0.080, "TNX": 0.005 },
            "VTI":  { "USDJPY": 0.005, "TNX": -0.005 }
        }
    });

    let payload_b = json!({
        "portfolio_pnl": {
            "total_pnl": -0.1811369,
            "by_ticker_total": {
                "NVDA": -0.0711653,
                "PLTR": -0.0575168,
                "MSFT": -0.0338570,
                "VTI":  -0.0185978
            },
            "by_factor_naive": {
                "SPY":    -0.0420000,
                "XLK":    -0.0620000,
                "MTUM":   -0.0390000,
                "XLC":    -0.0160000,
                "ACWI":   -0.0130000,
                "TNX":     0.0052749,
                "USDJPY":  0.0112420,
                "VIX":    -0.0256538
            },
            "by_factor_conditional_shapley": {
                "SPY":    -0.0410000,
                "XLK":    -0.0615000,
                "MTUM":   -0.0385000,
                "XLC":    -0.0165000,
                "ACWI":   -0.0135000,
                "TNX":     0.0051200,
                "USDJPY":  0.0106957,
                "VIX":    -0.0259526
            }
        },
        "ticker_betas_rel": {
            "NVDA": { "USDJPY": 0.040, "TNX": -1.780 },
            "MSFT": { "USDJPY": -0.120, "TNX": 0.650 },
            "PLTR": { "USDJPY": -0.080, "TNX": 0.005 },
            "VTI":  { "USDJPY": 0.005, "TNX": -0.005 }
        }
    });

    let run_a = AnalysisRunRecord {
        run_id: run_a_id.clone(),
        analysis_id: analysis_id.clone(),
        parent_run_id: None,
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        branch_label: "Original (AI Capex Unwind)".to_string(),
        operation_kind: AnalysisOperationKind::Origin,
        analysis_kind: AnalysisKind::Stress,
        scope_label: "Synthetic SGD Growth Book".to_string(),
        selector: Default::default(),
        resolved_positions: Vec::new(),
        holdings_weights: weights.clone(),
        holdings_basis: "hypothetical_weights".to_string(),
        nav_reporting: Some(100_000.0),
        reporting_currency: "SGD".to_string(),
        fx_rates_to_reporting: fx_tbl.clone(),
        fx_snapshot: Some(fx_snap.clone()),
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
        factor_shocks: shocks_a,
        factor_units: IndexMap::new(),
        locked_factors: Vec::new(),
        assumptions_summary: vec!["Curated AI Capex Unwind (frozen fixture)".to_string()],
        assumption_diff: Vec::new(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: "pin_frozen_a".to_string(),
        run_manifest: None,
        coverage: None,
        warnings: Vec::new(),
        payload: payload_a,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: None,
    };

    let mut run_b = run_a.clone();
    run_b.run_id = run_b_id.clone();
    run_b.parent_run_id = Some(run_a_id.clone());
    run_b.branch_label = "Edited Case (USDJPY -8%, TNX +30bp)".to_string();
    run_b.operation_kind = AnalysisOperationKind::Branch;
    run_b.factor_shocks = shocks_b;
    run_b.locked_factors = vec!["USDJPY".to_string(), "TNX".to_string()];
    run_b.input_pin_hash = "pin_frozen_b".to_string();
    run_b.payload = payload_b;

    let thread = AnalysisThreadRecord {
        analysis_id: analysis_id.clone(),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        title: "Frozen Phase 75 Fixture".to_string(),
        language: "en".to_string(),
        active_run_id: run_b_id.clone(),
        active_chart_id: None,
        active_comparison_id: None,
        active_currency: "SGD".to_string(),
        run_ids: vec![run_a_id, run_b_id],
        turns: Vec::new(),
        comparisons: Vec::new(),
        version: 1,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    state.store.save_analysis_run(&run_a).await.unwrap();
    state.store.save_analysis_run(&run_b).await.unwrap();
    let saved_th = state
        .store
        .save_analysis_thread(&thread, None)
        .await
        .unwrap();
    (saved_th, run_a, run_b)
}

/// 1. Exact Section 1 Numerical Target + Step C (JPY) -> Step D (SGD) currency regression +
///    Contrarian NVDA drill-down + JA Top-2 + Other + JA Explain Change.
#[tokio::test]
async fn section1_frozen_numerical_target_en_ja_and_contrarian_nvda() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_test_state(true, calls.clone(), None);
    let (thread, run_a, run_b) = seed_section1_frozen_runs(&state).await;

    // Step C: Switch original A to JPY (presentation-only, 0 new runs, 124.506777 JPY/SGD, ¥12,450,678)
    let step_c = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "元のケースに戻して、保有株数もショックも変えずに円建てで表示して。為替レートの出所と計算式も見せて。".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        step_c.run_id, run_a.run_id,
        "Step C must stay on original A (0 new runs)"
    );
    assert_eq!(
        step_c.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(step_c.reporting_currency.as_deref(), Some("JPY"));
    assert!(
        step_c.answer_markdown.contains("124.506777"),
        "Expected exact dated cross rate: {}",
        step_c.answer_markdown
    );
    assert!(
        step_c.answer_markdown.contains("¥12,450,678"),
        "Expected exact translated NAV: {}",
        step_c.answer_markdown
    );

    // Step D (EN): Supply explicit run B and reporting_currency=SGD right after JPY Step C!
    // Reproduces the exact live failure where JPY leaked into holding losses & facts[].currency.
    let step_d = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Why did my result improve versus the original? Rank the three holdings that contributed most to the change, in SGD, with the rest as Other. Don't change my assumptions.".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_b.run_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // ZERO new runs created, ZERO AI spend!
    assert_eq!(
        step_d.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(step_d.actual_cost_usd, 0.0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&thread.analysis_id))
        .await
        .unwrap();
    assert_eq!(
        runs_after.len(),
        2,
        "Read-only Step D must create 0 new runs"
    );

    // Currency consistency across summary, facts, charts, comparison — ZERO JPY leakage!
    assert_eq!(step_d.reporting_currency.as_deref(), Some("SGD"));
    assert!(
        !step_d.answer_markdown.contains('¥'),
        "Step D must not leak JPY symbol: {}",
        step_d.answer_markdown
    );
    for f in &step_d.facts {
        assert_eq!(f.currency, "SGD", "Every structured fact must be in SGD");
    }

    // Exact Section 1 headline & contrarian-safe narrative
    assert!(
        step_d
            .answer_markdown
            .contains("The loss narrowed by S$91.57, from S$18,205.26 to S$18,113.69"),
        "Exact headline missing:\n{}",
        step_d.answer_markdown
    );
    assert!(
        step_d
            .answer_markdown
            .contains("+0.091570 percentage points of NAV"),
        "Exact pp missing:\n{}",
        step_d.answer_markdown
    );
    assert!(
        step_d.answer_markdown.contains(
            "Smaller losses on MSFT and PLTR more than offset deeper losses on NVDA and VTI."
        ),
        "Contrarian-safe narrative missing:\n{}",
        step_d.answer_markdown
    );

    // Exact ranked holdings breakdown: 1. NVDA -S$316.53, 2. MSFT +S$264.30, 3. PLTR +S$148.32, 4. Other -S$4.52 (VTI)
    let cmp = step_d
        .comparison
        .as_ref()
        .expect("comparison payload required");
    assert_eq!(cmp.baseline_run_id.as_deref(), Some(run_a.run_id.as_str()));
    assert_eq!(cmp.target_run_id.as_deref(), Some(run_b.run_id.as_str()));
    assert!((cmp.headline_delta_reporting.unwrap() - 91.57).abs() < 1e-6);
    assert!((cmp.headline_delta_pct.unwrap() * 100.0 - 0.091570).abs() < 1e-6);
    let hb = cmp.holdings_breakdown.as_ref().expect("holdings_breakdown");
    assert_eq!(hb.rows.len(), 4, "Top 3 + Other = 4 rows");
    assert_eq!(hb.rows[0].key, "NVDA");
    assert!((hb.rows[0].delta_reporting.unwrap() - (-316.53)).abs() < 1e-6);
    assert!(
        hb.rows[0].contrarian,
        "NVDA moved opposite to the book improvement and MUST be flagged contrarian!"
    );
    assert_eq!(hb.rows[1].key, "MSFT");
    assert!((hb.rows[1].delta_reporting.unwrap() - 264.30).abs() < 1e-6);
    assert!(!hb.rows[1].contrarian);
    assert_eq!(hb.rows[2].key, "PLTR");
    assert!((hb.rows[2].delta_reporting.unwrap() - 148.32).abs() < 1e-6);
    assert_eq!(hb.rows[3].key, "__other__");
    assert!((hb.rows[3].delta_reporting.unwrap() - (-4.52)).abs() < 1e-6);
    assert_eq!(hb.rows[3].children_count, Some(1));
    assert_eq!(hb.rows[3].children[0].key, "VTI");
    assert!(hb.reconciled);

    // Direct factor breakdown independently sums to +S$91.57: USD/JPY +S$267.40, US 10Y -S$175.83
    let fb = cmp
        .factors_direct_breakdown
        .as_ref()
        .expect("factors_direct_breakdown");
    assert_eq!(fb.rows.len(), 2);
    assert_eq!(fb.rows[0].key, "USDJPY");
    assert!((fb.rows[0].delta_reporting.unwrap() - 267.40).abs() < 1e-6);
    assert_eq!(fb.rows[1].key, "TNX");
    assert!((fb.rows[1].delta_reporting.unwrap() - (-175.83)).abs() < 1e-6);
    assert!((fb.sum_delta_reporting.unwrap() - 91.57).abs() < 1e-6);
    assert!(fb.reconciled);
    // Separate Conditional Shapley view is also present and never added to holdings
    assert!(cmp.factors_shapley_breakdown.is_some());

    // Multi-view charts delivered: both Holdings & Factors A -> B bridge waterfalls
    assert_eq!(step_d.charts.len(), 2);
    assert!(step_d.charts[0].comparison_bridge.is_some());
    assert!(step_d.charts[1].comparison_bridge.is_some());

    // Contrarian NVDA click drill-down ("Why did this get worse while the whole book improved?")
    let nvda_click = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt:
                "Why did NVDA get worse while the whole book improved? Don't change my assumptions."
                    .to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_b.run_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            selection_context: Some(SelectionContext {
                analysis_id: Some(thread.analysis_id.clone()),
                run_id: Some(run_b.run_id.clone()),
                chart_id: Some(step_d.charts[0].chart_id.clone()),
                chart_version: Some(1),
                mark_type: Some("comparison_delta_bar".to_string()),
                mark_id: Some("NVDA".to_string()),
                comparison_id: cmp.comparison_id.clone(),
                baseline_run_id: Some(run_a.run_id.clone()),
                target_run_id: Some(run_b.run_id.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        nvda_click.answer_markdown.contains("-S$316.53"),
        "NVDA drill-down missing delta: {}",
        nvda_click.answer_markdown
    );
    assert!(
        nvda_click.answer_markdown.contains("Contrarian Offset"),
        "NVDA contrarian note missing: {}",
        nvda_click.answer_markdown
    );
    assert!(
        nvda_click.answer_markdown.contains("USDJPY") || nvda_click.answer_markdown.contains("TNX"),
        "NVDA factor terms missing: {}",
        nvda_click.answer_markdown
    );

    // JA Top-2 + Other on original A (must NOT emit spurious 1.000000 SGD/SGD identity FX!)
    let ja_top2 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "元のケースで損失への寄与が最も大きい銘柄は？上位2銘柄とその他に分けて、シンガポールドルで教えて。".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(ja_top2.reporting_currency.as_deref(), Some("SGD"));
    assert!(
        ja_top2.answer_markdown.contains("NVDA"),
        "JA Top-2 missing NVDA: {}",
        ja_top2.answer_markdown
    );
    assert!(
        ja_top2.answer_markdown.contains("PLTR"),
        "JA Top-2 missing PLTR: {}",
        ja_top2.answer_markdown
    );
    assert!(
        ja_top2.answer_markdown.contains("その他（2銘柄"),
        "JA Top-2 missing Other(2): {}",
        ja_top2.answer_markdown
    );
    assert!(
        !ja_top2.answer_markdown.contains("1.000000 SGD/SGD"),
        "Must not emit spurious identity FX!"
    );

    // JA Explain Change (B - A Top-3 + Other in SGD)
    let ja_why = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "元のケースと比べて、損失が減った理由を寄与度の変化が大きい順に上位3銘柄とその他に分けて、シンガポールドルで見せて。".to_string(),
            analysis_id: Some(thread.analysis_id.clone()),
            run_id: Some(run_b.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(ja_why.reporting_currency.as_deref(), Some("SGD"));
    assert!(
        ja_why.answer_markdown.contains("S$91.57"),
        "JA Explain Change missing S$91.57: {}",
        ja_why.answer_markdown
    );
    assert!(
        ja_why.answer_markdown.contains("NVDA")
            && ja_why.answer_markdown.contains("MSFT")
            && ja_why.answer_markdown.contains("PLTR")
    );
    assert!(
        ja_why.answer_markdown.contains("その他"),
        "JA Explain Change missing localized Other: {}",
        ja_why.answer_markdown
    );
}

/// 2. Live-Engine End-to-End Journey: Step A -> B -> C -> D + Free Presentation Actions +
///    Single-turn CASH-USD hypothetical + Non-USD cash fail-closed + Ambiguous Trim +
///    Currency contradiction clarification + Quote-first Gemini -> Child C -> A vs B / B vs C / A vs C.
#[tokio::test]
async fn live_engine_full_journey_usd_cash_hypothetical_and_quote_first_gemini() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_test_state(true, calls.clone(), None);
    let d11 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    // Step A: Fresh curated AI capex unwind in SGD with both Waterfall + Risk vs Cap on ONE run
    let a = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Run the curated AI capex unwind in SGD. Show the loss waterfall and risk versus capital.".to_string(),
            portfolio_holdings: Some(synthetic_4name_holdings()),
            portfolio_name: Some("SGD Growth Synthetic".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d11),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(a.operation_kind, AnalysisOperationKind::Origin);
    assert_eq!(a.reporting_currency.as_deref(), Some("SGD"));
    assert_eq!(a.charts.len(), 2);
    assert_eq!(a.charts[0].chart_type, AnalysisChartType::PnlWaterfall);
    assert_eq!(
        a.charts[1].chart_type,
        AnalysisChartType::RiskVsCapitalScatter
    );

    // Step B: Keep all other shocks fixed, USD/JPY -8%, TNX +50bp -> lock both
    let b = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and increase the existing US 10-year yield shock by another 50 bp. Rerun and lock those two assumptions.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(a.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(b.operation_kind, AnalysisOperationKind::Branch);
    let run_a_rec = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &a.run_id)
        .await
        .unwrap()
        .unwrap();
    let run_b_rec = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &b.run_id)
        .await
        .unwrap()
        .unwrap();
    assert!((run_b_rec.factor_shocks["USDJPY"] - (0.92_f64).ln()).abs() < 1e-10);
    assert!((run_b_rec.factor_shocks["TNX"] - 0.0030).abs() < 1e-10);
    for (k, v) in &run_a_rec.factor_shocks {
        if k != "USDJPY" && k != "TNX" {
            assert!(
                (run_b_rec.factor_shocks[k] - *v).abs() < 1e-12,
                "Non-edited shock {k} drifted!"
            );
        }
    }
    assert!(run_b_rec.locked_factors.contains(&"USDJPY".to_string()));
    assert!(run_b_rec.locked_factors.contains(&"TNX".to_string()));

    // Verify free presentation actions on comparison: "swap cases", "expand Other", "Show in yen"
    let why_b = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Why did my result change versus the original? Rank top 2 with Other in SGD. Don't change my assumptions.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let d_ab = why_b
        .comparison
        .as_ref()
        .unwrap()
        .headline_delta_pct
        .unwrap();

    let swapped = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "swap cases".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        swapped.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    let d_ba = swapped
        .comparison
        .as_ref()
        .unwrap()
        .headline_delta_pct
        .unwrap();
    assert!(
        (d_ba + d_ab).abs() < 1e-12,
        "Swap must exactly reverse delta sign: {d_ab} vs {d_ba}"
    );

    let expanded = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "expand Other".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        expanded
            .comparison
            .as_ref()
            .unwrap()
            .holdings_breakdown
            .as_ref()
            .unwrap()
            .rows
            .len()
            >= 4
    );

    // Explicit text vs explicit argument currency disagreement -> 1 concise clarification, 0 new runs
    let runs_before_conflict = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&a.analysis_id))
        .await
        .unwrap()
        .len();
    let conflict = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the change in JPY".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(conflict.action.kind, AnalysisActionKind::ClarifyAmbiguity);
    assert!(conflict.clarification.is_some());
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&a.analysis_id))
            .await
            .unwrap()
            .len(),
        runs_before_conflict
    );

    // Single-turn USD cash hypothetical on original AI capex unwind
    let hypo_usd = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What if I reduce my PLTR position by 10% of the current holding and keep the proceeds as USD cash? Use the same original AI capex unwind. Run this as a hypothetical only.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(hypo_usd.operation_kind, AnalysisOperationKind::Branch);
    assert!(
        hypo_usd.clarification.is_none(),
        "Full USD-cash hypothetical must execute in 1 turn"
    );
    let hypo_rec = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &hypo_usd.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        hypo_rec.parent_run_id.as_deref(),
        Some(a.run_id.as_str()),
        "Must branch from original A"
    );
    assert!((hypo_rec.holdings_weights["PLTR"] - 0.27).abs() < 1e-9);
    assert!(
        (hypo_rec.holdings_weights[CASH_USD_TICKER] - 0.03).abs() < 1e-9,
        "Must preserve explicit CASH-USD, not generic CASH!"
    );
    assert!(
        !hypo_rec.holdings_weights.contains_key("CASH"),
        "Must not silently substitute generic CASH"
    );

    // Non-USD proceeds cash MUST fail closed before creating any branch!
    let runs_before_sgd_cash = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&a.analysis_id))
        .await
        .unwrap()
        .len();
    let hypo_sgd_cash = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What if I reduce my PLTR position by 10% of the current holding and keep the proceeds as SGD cash? Run this as a hypothetical only.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(a.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        hypo_sgd_cash.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert!(hypo_sgd_cash.clarification.is_some());
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&a.analysis_id))
            .await
            .unwrap()
            .len(),
        runs_before_sgd_cash,
        "Non-USD cash must create 0 branches"
    );

    // Genuinely ambiguous "Trim PLTR by 10" -> clarifies & retains cash destination
    let ambig = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Trim PLTR by 10 and keep proceeds as USD cash".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(a.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(ambig.action.kind, AnalysisActionKind::ClarifyAmbiguity);
    let opts = &ambig.clarification.as_ref().unwrap().options;
    assert!(opts.iter().any(|o| o.follow_up_prompt.contains("USD cash")));

    // Quote-first Gemini challenge -> 0 model calls!
    let quote_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Check whether the USD/JPY and rate assumptions are coherent as of the original date. Keep both locks. Quote first, then show me any proposed changes before rerunning.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(quote_resp.action.kind, AnalysisActionKind::QuoteReviewCost);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Quote-first must invoke 0 model calls"
    );
    assert!(quote_resp.cost_quote.is_some());
    assert!(
        quote_resp.answer_markdown.contains("USDJPY") && quote_resp.answer_markdown.contains("TNX")
    );
    assert!(quote_resp.answer_markdown.contains("OFF"));

    // Explicitly approve bounded Gemini review -> then apply alternative as child C -> compare A vs C!
    let rev_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt:
                "Ask Gemini to check those assumptions as of the original date. Keep both locks."
                    .to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.20),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(rev_resp.review.as_ref().unwrap().suggested_patch.is_some());

    let c = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Run Gemini's alternative as a third case.".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            run_id: Some(b.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(c.operation_kind, AnalysisOperationKind::Branch);
    let cmp_ac = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Compare A with C".to_string(),
            analysis_id: Some(a.analysis_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        cmp_ac
            .comparison
            .as_ref()
            .unwrap()
            .baseline_run_id
            .as_deref(),
        Some(a.run_id.as_str())
    );
    assert_eq!(
        cmp_ac.comparison.as_ref().unwrap().target_run_id.as_deref(),
        Some(c.run_id.as_str())
    );
}

/// 3. Comparison invariants: self-compare = 0, near-zero net with huge offsets, added/exited holdings,
///    differing NAV size-vs-return bridge.
#[tokio::test]
async fn comparison_edge_invariants_self_zero_offsets_added_exited_and_nav_bridge() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_test_state(true, calls, None);
    let (_, run_a, mut run_b) = seed_section1_frozen_runs(&state).await;

    // Self-compare = 0
    let self_cmp =
        compute_ordered_comparison(&run_a, &run_a, &[], &CompareRequestOptions::default()).unwrap();
    assert_eq!(self_cmp.headline_delta_pct, Some(0.0));
    assert_eq!(self_cmp.headline_delta_reporting, Some(0.0));
    assert!(self_cmp.driver_differences.is_empty());

    // Near-zero net change masking huge offsetting moves (+5% vs -5%)
    run_b.payload["portfolio_pnl"]["total_pnl"] = json!(-0.1820526);
    run_b.payload["portfolio_pnl"]["by_ticker_total"] = json!({
        "NVDA": -0.1180000, // -5.00 pp worse
        "PLTR": -0.0090000, // +5.00 pp better
        "MSFT": -0.0365000,
        "VTI":  -0.0185526
    });
    let offset_cmp =
        compute_ordered_comparison(&run_a, &run_b, &[], &CompareRequestOptions::default()).unwrap();
    assert!(offset_cmp.headline_delta_pct.unwrap().abs() < 1e-9);
    assert!(
        offset_cmp.summary_markdown.contains("near zero")
            || offset_cmp.summary_markdown.contains("offset")
    );
    let hb = offset_cmp.holdings_breakdown.as_ref().unwrap();
    assert!(hb
        .all_rows
        .iter()
        .any(|r| r.key == "NVDA" && (r.delta_pct + 0.05).abs() < 1e-6));
    assert!(hb
        .all_rows
        .iter()
        .any(|r| r.key == "PLTR" && (r.delta_pct - 0.05).abs() < 1e-6));

    // Added & exited holdings + differing NAV size-vs-return bridge
    run_b.nav_reporting = Some(150_000.0);
    run_b.holdings_weights.shift_remove("VTI");
    run_b.holdings_weights.insert("GLD".to_string(), 0.15);
    run_b.payload["portfolio_pnl"]["by_ticker_total"] = json!({
        "NVDA": -0.0680000,
        "PLTR": -0.0590000,
        "MSFT": -0.0365000,
        "GLD":   0.0100000
    });
    run_b.payload["portfolio_pnl"]["total_pnl"] = json!(-0.1535000);
    let diff_cmp =
        compute_ordered_comparison(&run_a, &run_b, &[], &CompareRequestOptions::default()).unwrap();
    let comp = diff_cmp.comparability.as_ref().unwrap();
    assert!(!comp.same_nav);
    assert!(!comp.same_holdings);
    assert!(comp.nav_size_effect_reporting.is_some());
    assert!(comp.common_nav_delta_reporting.is_some());
    // Phase 76 honesty invariant: when BOTH shocks and holdings change AND an added/exited holding
    // (GLD/VTI) lacks an observed counterfactual return, Nami must NEVER substitute 0.0 to fabricate
    // an allocation/shock split — it marks attribution_status="partial" and names the missing tickers.
    assert_eq!(comp.attribution_status, "partial");
    assert!(comp.unknown_return_tickers.contains(&"GLD".to_string()));
    assert!(comp.unavailable_reason.is_some());
    // When shocks are identical, full exit/entry attribution IS exact with 0 shock & 0 interaction:
    let mut run_b_same_shocks = run_b.clone();
    run_b_same_shocks.factor_shocks = run_a.factor_shocks.clone();
    let same_shock_diff = compute_ordered_comparison(
        &run_a,
        &run_b_same_shocks,
        &[],
        &CompareRequestOptions::default(),
    )
    .unwrap();
    let comp_same = same_shock_diff.comparability.as_ref().unwrap();
    assert_eq!(comp_same.attribution_status, "exact");
    assert!(comp_same.allocation_effect_pct.is_some());
    assert_eq!(comp_same.shock_effect_pct, Some(0.0));
    assert_eq!(comp_same.interaction_residual_pct, Some(0.0));
    let rows = &diff_cmp.holdings_breakdown.as_ref().unwrap().all_rows;
    assert_eq!(
        rows.iter().find(|r| r.key == "GLD").unwrap().status,
        "added"
    );
    assert_eq!(
        rows.iter().find(|r| r.key == "VTI").unwrap().status,
        "exited"
    );
}

/// 4. Authenticated OAuth 2.1 Streamable HTTP `/mcp` contract, schema fingerprint, strict
///    `selection_context` validation, legacy compat, `compare_analyses` fail-closed, and flag-off denial.
#[tokio::test]
async fn mcp_schema_fingerprint_diagnostics_strict_validation_and_flag_off() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_test_state(true, calls.clone(), None);
    let (thread, run_a, run_b) = seed_section1_frozen_runs(&state).await;
    let app = build_router(state);

    // Mint OAuth 2.1 access token via full DCR + PKCE
    let reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/register")
                .header("host", "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_name": "Phase75 MCP Harness",
                        "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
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
    let reg_v: Value =
        serde_json::from_slice(&to_bytes(reg.into_body(), usize::MAX).await.unwrap()).unwrap();
    let client_id = reg_v["client_id"].as_str().unwrap().to_string();
    let verifier = "phase75_pkce_verifier_string_0123456789abcdef";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge={challenge}&code_challenge_method=S256&scope=portfolio%3Aread+portfolio%3Awrite+analytics%3Arun+optimize%3Arun+scenario%3Arun&state=s75&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
                ))
                .header("host", "nami-test.example.org")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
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
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    let auth_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header("host", "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, &csrf_cookie)
                .body(Body::from(format!(
                    "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge={challenge}&code_challenge_method=S256&scope=portfolio%3Aread+portfolio%3Awrite+analytics%3Arun+optimize%3Arun+scenario%3Arun&state=s75&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase75-test-passcode&decision=approve"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = auth_post
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let tok_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header("host", "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let tok_v: Value =
        serde_json::from_slice(&to_bytes(tok_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let token = tok_v["access_token"].as_str().unwrap().to_string();

    let call_mcp = |payload: Value| {
        let app_c = app.clone();
        let tok_c = token.clone();
        async move {
            let res = app_c
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/mcp")
                        .header("host", "nami-test.example.org")
                        .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(&to_bytes(res.into_body(), usize::MAX).await.unwrap())
                .unwrap()
        }
    };

    // 1. initialize returns derived tool count, catalog_version, and schema_fingerprint
    let init = call_mcp(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).await;
    let init_fp = init["result"]["_meta"]["schema_fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(init_fp.starts_with("sha256:"));
    assert_eq!(
        init["result"]["_meta"]["catalog_version"],
        ANALYSIS_CATALOG_VERSION
    );
    assert_eq!(init["result"]["_meta"]["advertised_tool_count"], 48);

    // 2. tools/list has all 48 tools in full mode, annotations on all 6 interactive tools, and full Phase 75 schemas
    let listed = call_mcp(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 48);
    let ask_tool = tools.iter().find(|t| t["name"] == "ask_analysis").unwrap();
    assert!(ask_tool["annotations"]["title"].is_string());
    let sc_props = &ask_tool["inputSchema"]["properties"]["selection_context"]["properties"];
    assert!(sc_props.get("comparison_id").is_some());
    assert!(sc_props.get("baseline_run_id").is_some());
    assert!(sc_props.get("x_shock_native").is_some());
    let cmp_tool = tools
        .iter()
        .find(|t| t["name"] == "compare_analyses")
        .unwrap();
    assert!(cmp_tool["inputSchema"]["properties"]
        .get("baseline_run_id")
        .is_some());
    assert!(cmp_tool["inputSchema"]["properties"].get("swap").is_some());
    assert!(cmp_tool["inputSchema"]["properties"]
        .get("expand_other")
        .is_some());

    // 3. get_analysis(action="diagnostics") returns matching schema_fingerprint, build_revision, resource_version, capabilities
    let diag = call_mcp(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_analysis","arguments":{"action":"diagnostics"}}})).await;
    let dsc = &diag["result"]["structuredContent"];
    assert_eq!(dsc["catalog_version"], ANALYSIS_CATALOG_VERSION);
    assert_eq!(dsc["resource_version"], ANALYSIS_WIDGET_RESOURCE_VERSION);
    assert_eq!(dsc["schema_fingerprint"], init_fp);
    assert_eq!(dsc["advertised_tool_count"], 48);
    assert!(dsc["build_revision"].is_string());
    assert_eq!(dsc["capabilities"]["comparison_bridge"], true);
    assert_eq!(dsc["capabilities"]["cash_usd_hypothetical"], true);
    assert!(
        dsc["interactive_tool_schemas"]["compare_analyses"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "baseline_run_id")
    );

    // 4. Malformed selection_context is REJECTED explicitly (never silently dropped!)
    let bad_sc = call_mcp(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ask_analysis","arguments":{"prompt":"Explain this","run_id":run_b.run_id,"selection_context":"not-an-object"}}})).await;
    assert_eq!(bad_sc["result"]["isError"], true);
    assert!(bad_sc["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Invalid 'selection_context'"));

    // 5. compare_analyses missing run ID fails closed + ordered compare returns full Phase 75 bridge + multi-view _meta
    let missing_cmp = call_mcp(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"compare_analyses","arguments":{"baseline_run_id":run_a.run_id,"target_run_id":"anrun_does_not_exist"}}})).await;
    assert_eq!(missing_cmp["result"]["isError"], true);

    let ok_cmp = call_mcp(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"compare_analyses","arguments":{"baseline_run_id":run_a.run_id,"target_run_id":run_b.run_id,"analysis_id":thread.analysis_id,"reporting_currency":"SGD","top_n":3}}})).await;
    assert_ne!(ok_cmp["result"]["isError"], true);
    let csc = &ok_cmp["result"]["structuredContent"];
    assert!((csc["headline_delta_reporting"].as_f64().unwrap() - 91.57).abs() < 1e-6);
    assert_eq!(csc["holdings_breakdown"]["rows"][0]["key"], "NVDA");
    assert_eq!(csc["holdings_breakdown"]["rows"][0]["contrarian"], true);
    assert_eq!(
        ok_cmp["result"]["_meta"]["chart_specs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // 6. resources/read returns widget HTML + resourceVersion + openai/widgetDescription
    let res_read = call_mcp(json!({"jsonrpc":"2.0","id":7,"method":"resources/read","params":{"uri":"ui://nami/analysis-chart.html"}})).await;
    let item = &res_read["result"]["contents"][0];
    assert_eq!(
        item["_meta"]["resourceVersion"],
        ANALYSIS_WIDGET_RESOURCE_VERSION
    );
    assert!(item["_meta"]["openai/widgetDescription"].is_string());
    assert!(item["text"]
        .as_str()
        .unwrap()
        .contains("renderComparisonBridge"));

    // 7. Flag-off denial via HTTP /api/analysis/compare (404 when INTERACTIVE_ANALYSIS_ENABLED=false)
    let state_off = build_test_state(false, calls, None);
    let app_off = build_router(state_off);
    let unlock_off = app_off
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "passcode": "phase75-test-passcode" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie_off = unlock_off
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let denied = app_off
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/compare")
                .header(header::COOKIE, &cookie_off)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "run_ids": ["a", "b"] }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
}

/// 5. Phase 74 Retention: 5x5 edited AI Capex heatmap all 25 cells independently verified against engine,
///    plus 24 unseen EN/JA paraphrase & full-width numeral routing checks + latency budget check.
#[tokio::test]
async fn phase74_retention_25cell_heatmap_unseen_paraphrases_and_latency() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = build_test_state(true, calls, None);
    let d11 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    // Create AI Capex Unwind run A, edit USDJPY -8% & TNX +50bp -> run B, generate 5x5 heatmap
    let run_a = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            portfolio_holdings: Some(synthetic_4name_holdings()),
            portfolio_name: Some("Retention Book".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d11),
            scenario_key: Some("ai_capex_unwind".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let hm_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show a 5x5 heatmap of portfolio P&L for USD/JPY from -10% to +10% and SPY from -20% to 0%, in 5 percentage point steps.".to_string(),
            analysis_id: Some(run_a.analysis_id.clone()),
            run_id: Some(run_a.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let hm_chart = hm_resp.chart.as_ref().unwrap();
    let hm = hm_chart.heatmap.as_ref().unwrap();
    assert_eq!(hm.cells.len(), 25);

    // Independently recompute all 25 cells directly against `evaluate_shocks_for_portfolio`
    let pf = Portfolio::new(
        "p",
        "Retention Book",
        synthetic_4name_holdings(),
        Some("SPY".to_string()),
    )
    .unwrap();
    let mut cell14 = None;
    for c in &hm.cells {
        let mut sh = run_a.factor_shocks.clone();
        sh.insert(c.x_factor.clone(), c.x_shock_native);
        sh.insert(c.y_factor.clone(), c.y_shock_native);
        let out = evaluate_shocks_for_portfolio(&state.deps, &pf, &sh, None, false, 4.0, Some(d11))
            .await
            .unwrap();
        assert!(
            (out.pnl.total_pnl - c.pnl_pct).abs() < 1e-9,
            "Cell ({},{}) mismatch",
            c.row_idx,
            c.col_idx
        );
        if c.row_idx == 1 && c.col_idx == 4 {
            cell14 = Some(c.clone());
        }
    }
    let c14 = cell14.unwrap();
    assert_eq!(c14.x_label, "+10%");
    assert_eq!(c14.y_label, "-15%");

    // Read-only explain cell (1, 4) creates 0 new runs
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&run_a.analysis_id))
        .await
        .unwrap()
        .len();
    let exp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: format!(
                "Explain cell (1, 4): USDJPY +10%, SPY -15%: {:+.2}%",
                c14.pnl_pct * 100.0
            ),
            analysis_id: Some(run_a.analysis_id.clone()),
            run_id: Some(hm_resp.run_id.clone()),
            selected_cell: Some((1, 4)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        exp.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&run_a.analysis_id))
            .await
            .unwrap()
            .len(),
        runs_before
    );

    // 24 unseen EN/JA paraphrase & full-width numeral NL routing checks
    let known = vec!["PLTR".into(), "NVDA".into(), "MSFT".into(), "VTI".into()];
    let cases: Vec<(&str, AnalysisActionKind, bool)> = vec![
        ("How much smaller did my loss get vs the starting case?", AnalysisActionKind::ExplainResult, true),
        ("What drove the difference between this run and the original?", AnalysisActionKind::ExplainResult, true),
        ("Which holdings helped most vs original? Top 3 plus Other in SGD.", AnalysisActionKind::ExplainResult, true),
        ("Which holdings hurt most versus the baseline? Do not change assumptions.", AnalysisActionKind::ExplainResult, true),
        ("前のケースから損失が小さくなった要因を上位３銘柄とその他でSGD表示して", AnalysisActionKind::ExplainResult, true),
        ("元のケースとの差分をファクター別に円建てで教えて。前提は固定で。", AnalysisActionKind::ExplainResult, true),
        ("Why did NVDA get worse even though total P&L improved?", AnalysisActionKind::ExplainSelection, true),
        ("swap cases", AnalysisActionKind::CompareRuns, false),
        ("ケースを入れ替えて", AnalysisActionKind::CompareRuns, false),
        ("expand Other", AnalysisActionKind::CompareRuns, false),
        ("その他を展開して", AnalysisActionKind::CompareRuns, false),
        ("Show in yen", AnalysisActionKind::SwitchPresentationCurrency, false),
        ("円建てで見せて", AnalysisActionKind::SwitchPresentationCurrency, false),
        ("show the original again", AnalysisActionKind::ExplainResult, false),
        ("Quote first before checking assumptions with Gemini", AnalysisActionKind::QuoteReviewCost, false),
        ("Geminiレビューの事前見積を先に出して", AnalysisActionKind::QuoteReviewCost, false),
        ("Cut PLTR by １０％ of current holding and park proceeds in USD cash as a hypothetical", AnalysisActionKind::EditPositionHypothetical, false),
        ("PLTRを現在の保有の10%減らしてUSD現金で持つ仮説を実行", AnalysisActionKind::EditPositionHypothetical, false),
        ("Trim PLTR by 10", AnalysisActionKind::ClarifyAmbiguity, false),
        ("PLTRを１０削減", AnalysisActionKind::ClarifyAmbiguity, false),
        ("元のケースで損失への寄与が最も大きい銘柄は？上位２銘柄とその他に分けて、シンガポールドルで教えて。", AnalysisActionKind::ExplainResult, false),
        ("Top 2 losers plus Other in SGD", AnalysisActionKind::SwitchChartView, false),
        ("Explain why this shock was -15% without changing anything", AnalysisActionKind::ExplainResult, false),
        ("Compare A with C", AnalysisActionKind::CompareRuns, false),
    ];
    for (p, expected_kind, expect_why) in cases {
        let act = parse_analysis_prompt(p, &known, None, None);
        assert_eq!(
            act.kind, expected_kind,
            "Prompt misrouted: {p:?} -> {:?}",
            act
        );
        if expect_why {
            assert!(
                act.asks_why_changed,
                "Expected asks_why_changed=true for: {p:?}"
            );
        }
    }

    // Latency check on repeat ordered comparison (< 50 ms p50 locally)
    let (_, fa, fb) = seed_section1_frozen_runs(&state).await;
    let t0 = Instant::now();
    for _ in 0..20 {
        let _ =
            compute_ordered_comparison(&fa, &fb, &[], &CompareRequestOptions::default()).unwrap();
    }
    let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    assert!(
        avg_ms < 50.0,
        "Comparison engine too slow: {avg_ms:.2} ms avg"
    );
}
