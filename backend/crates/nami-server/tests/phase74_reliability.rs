//! Phase 74 P0/P1 Reliability Regression Suite.
//!
//! Covers:
//! 1. P0 #1: Explain selected heatmap cell / quoted labels NEVER mutate state or create runs;
//!    typed SelectionContext, exact cell explanation, idempotent Branch from cell, true parent vs nearest cell.
//! 2. P0 #2: Canonical scenario matching ("curated AI capex unwind" never matches "rate"),
//!    multi-view from one calculation, history reference resolution, ambiguity follow-through,
//!    and 40+ paired EN/JA intent tests with negative controls.
//! 3. P0 #3: Single dated 9-currency FX resolver (no 111.1111 sample fallback; 161.5599976 / 1.29760003 = 124.50678),
//!    no raw `{:+.2}%` tokens, All Saved household coverage disclosure & 1-cent rounding reconciliation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartType, AnalysisKind, AnalysisOperationKind, SelectionContext,
};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::errors::Result;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{
    PortfolioHoldingsMode, PortfolioOptimizeRequest, PortfolioSnapshotRecord, SavedPortfolioRecord,
};
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_core::wealth::{
    AssetClass, GroupSnapshotRecord, LiquidityTier, PortfolioGroupRecord, PortfolioRole,
    PositionInputMode, PositionRecord, RiskProxyConfig, RiskProxyMode, UnifiedPortfolioSelector,
    ValuationMethod,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{
    evaluate_shocks_for_portfolio, PredictiveRefreshSingleFlight, ScenarioEngineDeps,
    ScenarioSingleFlight,
};
use nami_server::analysis_nl::parse_analysis_prompt;
use nami_server::analysis_service::{
    ask_analysis, branch_from_heatmap_cell, build_chart_spec_for_run, create_analysis_run,
    preset_stress_shocks, resolve_dated_fx_snapshot, AskAnalysisInput, BranchCellOutcome,
    CreateAnalysisRunInput, DEFAULT_ANALYSIS_OWNER,
};
use nami_server::build_router;
use nami_server::metrics::{aggregate as aggregate_metrics, LogEntry};
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use nami_server::wealth_service::{
    apply_household_migration, compute_selector_performance, evaluate_selector_mtm,
    preview_household_migration, revert_household_migration, run_wealth_optimization_sync,
};
use serde_json::{json, Value};
use tower::ServiceExt;

/// Deterministic multi-currency market fixture pinned to exact 2026-12-11 FX rates
/// from the Phase 74 specification:
/// - USD/JPY = 161.5599976
/// - USD/SGD = 1.29760003
///
/// Implied JPY/SGD = 124.5067769... (100,000 SGD -> ~12,450,678 JPY).
struct FrozenPhase74Market;

impl FrozenPhase74Market {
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
            "ETH-USD" => 3_800.0,
            "ETHX-USD" => 38.0,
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
        let idio = (Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(977).wrapping_add(19)),
        ) - 0.5)
            * 0.030;
        match ticker {
            "PLTR" => 1.90 * mkt + 1.70 * tech + idio * 1.95,
            "NVDA" => 1.50 * mkt + 1.30 * tech + idio * 1.10,
            "MSFT" | "AAPL" | "GOOG" | "AMZN" => 0.95 * mkt + 0.55 * tech + idio * 0.55,
            "VTI" | "SPY" | "ACWI" => 1.00 * mkt + idio * 0.18,
            "XLK" => 1.15 * mkt + 1.05 * tech + idio * 0.35,
            "USDJPY=X" | "JPYUSD=X" => 0.25 * mkt + 1.00 * fx + idio * 0.20,
            "EWJ" => 0.80 * mkt + 0.45 * fx + idio * 0.40,
            "SHY" => -0.05 * mkt + idio * 0.05,
            "^VIX" | "^VIX3M" => -2.2 * mkt + idio * 0.6,
            "^TNX" => 0.35 * mkt + idio * 0.3,
            "USDSGD=X" | "USDHKD=X" | "EURUSD=X" | "GBPUSD=X" | "USDCAD=X" | "AUDUSD=X"
            | "USDCHF=X" => idio * 0.04,
            _ => 0.85 * mkt + idio * 0.55,
        }
    }
}

#[async_trait]
impl MarketDataProvider for FrozenPhase74Market {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        // `fetch_daily_prices` takes an exclusive `end` date (matching Yahoo Finance & `valuation.rs`).
        let end_d = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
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
        // `fetch_daily_prices` takes an exclusive `end` date (matching Yahoo Finance & `valuation.rs`).
        let end_d = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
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
        let available: Vec<String> = tickers
            .iter()
            .filter(|tk| !tk.eq_ignore_ascii_case("UNPRICED_PRIV"))
            .cloned()
            .collect();
        let mut rows = Vec::with_capacity(dates.len());
        for (i, _) in dates.iter().enumerate() {
            let is_last = i + 1 == dates.len();
            let row = available
                .iter()
                .map(|tk| {
                    let base = Self::base_price(tk);
                    if is_last || tk.ends_with("=X") {
                        base
                    } else {
                        base * (1.0 - 0.002 * ((dates.len() - 1 - i) as f64).min(5.0))
                    }
                })
                .collect();
            rows.push(row);
        }
        Ok(TimeSeriesMatrix {
            dates,
            columns: available,
            rows,
        })
    }
}

#[derive(Clone, Copy)]
enum StubMode {
    ValidAlternative,
    IllegalLockOverride,
    MalformedJson,
}

struct StubGemini {
    mode: Mutex<StubMode>,
    calls: AtomicUsize,
    captured_prompts: Mutex<Vec<String>>,
}

impl StubGemini {
    fn new(mode: StubMode) -> Self {
        Self {
            mode: Mutex::new(mode),
            calls: AtomicUsize::new(0),
            captured_prompts: Mutex::new(Vec::new()),
        }
    }
    fn set_mode(&self, mode: StubMode) {
        *self.mode.lock().unwrap() = mode;
    }
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn captured(&self) -> Vec<String> {
        self.captured_prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl GeminiTransport for StubGemini {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.generate_content_single_attempt(req).await
    }

    async fn generate_content_single_attempt(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.captured_prompts
            .lock()
            .unwrap()
            .push(format!("{}\n{}", req.system_instruction, req.user_message));
        let mode = *self.mode.lock().unwrap();
        let text = match mode {
            StubMode::ValidAlternative => json!({
                "observed_facts": ["Test stub fact."],
                "calculated_values": ["Test stub calc."],
                "model_judgments": ["Test stub judgment."],
                "issues": [{
                    "code": "corr_check",
                    "severity": "warn",
                    "title": "Test correlation note",
                    "detail": "Tech beta amplification under elevated yields.",
                    "evidence_ref": "pinned_factor_covariance",
                    "uncertainty": "Moderate"
                }],
                "assumptions_to_retain": ["USDJPY", "TNX"],
                "uncertainty_notes": ["Standard uncertainty."],
                "unresolved_questions": [],
                "has_defensible_alternative": true,
                "no_alternative_reason": null,
                "alternative_label": "Broader Risk-Off",
                "alternative_summary": "Deepen XLK while respecting locked USDJPY and TNX.",
                "proposed_factor_changes": [{
                    "factor": "XLK",
                    "proposed_shock": -0.15,
                    "rationale": "Duration sensitivity under +125bp rates."
                }]
            })
            .to_string(),
            StubMode::IllegalLockOverride => json!({
                "observed_facts": ["Test fact."],
                "calculated_values": ["Test calc."],
                "model_judgments": ["Attempts lock override."],
                "issues": [],
                "assumptions_to_retain": [],
                "uncertainty_notes": [],
                "unresolved_questions": [],
                "has_defensible_alternative": true,
                "no_alternative_reason": null,
                "alternative_label": "Bad Lock Override",
                "alternative_summary": "Tries to move locked USDJPY.",
                "proposed_factor_changes": [{
                    "factor": "USDJPY",
                    "proposed_shock": 0.02,
                    "rationale": "Illegal lock override"
                }]
            })
            .to_string(),
            StubMode::MalformedJson => "{not-json".to_string(),
        };
        Ok(GenerateContentResponse {
            text: Some(text),
            usage: UsageTokens {
                tokens_in: 420,
                tokens_out: 240,
                thinking: 80,
            },
            grounding_chunks: Vec::new(),
            ..Default::default()
        })
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

fn make_test_state_with_gemini(daily_cost_cap_usd: f64) -> (AppState, Arc<StubGemini>) {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: daily_cost_cap_usd,
        daily_llm_run_cap: 60,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };

    let market: Arc<dyn MarketDataProvider> = Arc::new(FrozenPhase74Market);
    let store = Arc::new(InMemoryFirestoreStore::new());
    let gemini = Arc::new(StubGemini::new(StubMode::ValidAlternative));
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
    let state = AppState {
        config: cfg,
        deps,
        store,
        gemini_transport: gemini.clone(),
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
        passcode_override: Some("phase74-test-passcode".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("/tmp")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    };
    (state, gemini)
}

fn make_test_state() -> AppState {
    make_test_state_with_gemini(5.0).0
}

fn p0_synthetic_holdings() -> IndexMap<String, f64> {
    let mut h = IndexMap::new();
    h.insert("PLTR".to_string(), 0.30);
    h.insert("NVDA".to_string(), 0.30);
    h.insert("MSFT".to_string(), 0.25);
    h.insert("VTI".to_string(), 0.15);
    h
}

/// P0 #1: Explaining a selected heatmap cell (both generic prompt and website generated text
/// containing quoted factor numbers like `USDJPY +10%, SPY -15%`) MUST be strictly read-only:
/// zero new runs created, zero shocks edited, exact explanation of `(1, 4)` returned.
#[tokio::test]
async fn p0_1_explain_selected_heatmap_cell_never_mutates_or_regenerates_grid() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    // Step 1: Origin run on US Rates & Inflation Shock (SPY -8%, TNX +75bp) in SGD 100,000
    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Synthetic SGD 100k".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .expect("origin run");

    // Step 2: Edit USD/JPY -8% below spot & add +50 bp to TNX
    let edit_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and add 50 bp to TNX.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            expected_thread_version: None,
            selector: None,
            portfolio_holdings: None,
            portfolio_name: None,
            portfolio_nav: None,
            reporting_currency: None,
            as_of_date: None,
            selected_id: None,
            selected_cell: None,
            allow_paid_review: false,
            allow_search: false,
            max_approved_cost_usd: None,
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("edit shocks");
    assert_eq!(edit_resp.action.kind, AnalysisActionKind::EditShocks);

    // Step 3: Build 5x5 sensitivity heatmap (USD/JPY -10%..+10%, SPY -20%..0%, 5pp steps)
    let hm_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show a heatmap of portfolio P&L for USD/JPY moves from -10% to +10% and SPY moves from -20% to 0%, both in 5 percentage point steps.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(edit_resp.run_id.clone()),
            expected_thread_version: None,
            selector: None,
            portfolio_holdings: None,
            portfolio_name: None,
            portfolio_nav: None,
            reporting_currency: None,
            as_of_date: None,
            selected_id: None,
            selected_cell: None,
            allow_paid_review: false,
            allow_search: false,
            max_approved_cost_usd: None,
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("heatmap");
    assert_eq!(
        hm_resp.action.kind,
        AnalysisActionKind::GenerateSensitivityHeatmap
    );
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    assert_eq!(runs_before, 3, "origin + edit + heatmap = 3 runs");

    // Step 4a: "Explain this selected heatmap cell" with selected_cell (1, 4)
    let explain_a = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Explain this selected heatmap cell".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(hm_resp.run_id.clone()),
            expected_thread_version: None,
            selector: None,
            portfolio_holdings: None,
            portfolio_name: None,
            portfolio_nav: None,
            reporting_currency: None,
            as_of_date: None,
            selected_id: Some("cell_1_4".to_string()),
            selected_cell: Some((1, 4)),
            allow_paid_review: false,
            allow_search: false,
            max_approved_cost_usd: None,
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("explain a");
    assert_eq!(
        explain_a.action.kind,
        AnalysisActionKind::ExplainSelection,
        "Explain this selected heatmap cell must NOT regenerate a heatmap"
    );
    assert_eq!(
        explain_a.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(explain_a.run_id, hm_resp.run_id);
    assert_eq!(explain_a.actual_cost_usd, 0.0);

    // Step 4b: Website generated text containing quoted coordinates MUST NOT branch/edit shocks!
    let explain_b = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Explain cell (1, 4): USDJPY +10%, SPY -15%: -21.32% (-S$21.3k)".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(hm_resp.run_id.clone()),
            expected_thread_version: None,
            selector: None,
            portfolio_holdings: None,
            portfolio_name: None,
            portfolio_nav: None,
            reporting_currency: None,
            as_of_date: None,
            selected_id: Some("cell_1_4".to_string()),
            selected_cell: Some((1, 4)),
            allow_paid_review: false,
            allow_search: false,
            max_approved_cost_usd: None,
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("explain b");
    assert_eq!(
        explain_b.action.kind,
        AnalysisActionKind::ExplainSelection,
        "Generated prompt with cell coordinates must NEVER trigger EditShocks"
    );
    assert_eq!(
        explain_b.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert_eq!(explain_b.run_id, hm_resp.run_id);

    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    assert_eq!(
        runs_after, runs_before,
        "Read-only explain calls must create ZERO new analysis runs"
    );
}

/// P0 #2: "Run the curated AI capex unwind in SGD..." MUST NOT match "rate" inside "curated",
/// AND "explain why this shock was -15%" MUST NOT parse an edit!
#[test]
fn p0_2_curated_ai_capex_never_matches_rate_and_explain_never_edits() {
    let (key, label, _) = preset_stress_shocks(
        "Run the curated AI capex unwind in SGD. Show the losses by holding as a waterfall.",
    )
    .unwrap();
    assert_eq!(
        key, "ai_capex_unwind",
        "Substring 'rate' in 'curated' must NEVER select US Rates & Inflation Shock (got {key}: {label})"
    );

    let parsed = parse_analysis_prompt(
        "explain why this shock was -15%",
        &["PLTR".into(), "NVDA".into()],
        None,
        None,
    );
    assert_ne!(
        parsed.kind,
        AnalysisActionKind::EditShocks,
        "Interrogative explain prompt must never parse as EditShocks"
    );
}

/// P0 #3: Single dated FX resolver (161.5599976 JPY/USD & 1.29760003 SGD/USD -> 124.50678 JPY/SGD,
/// NOT 111.1111 sample fallback) AND zero raw `{:+.2}%` tokens in Japanese translation response.
#[tokio::test]
async fn p0_3_dated_fx_resolver_replaces_sample_111_fallback_and_no_raw_format_token() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Synthetic SGD 100k".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("ai_capex_unwind".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .expect("origin");

    let jpy_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "元のケースに戻して、保有株数もショックも変えずに円建てで表示して。為替レートの出所と計算式も見せて。".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            expected_thread_version: None,
            selector: None,
            portfolio_holdings: None,
            portfolio_name: None,
            portfolio_nav: None,
            reporting_currency: None,
            as_of_date: None,
            selected_id: None,
            selected_cell: None,
            allow_paid_review: false,
            allow_search: false,
            max_approved_cost_usd: None,
            client_surface: Some("mcp".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("jpy switch");

    assert_eq!(
        jpy_resp.action.kind,
        AnalysisActionKind::SwitchPresentationCurrency
    );
    assert!(
        !jpy_resp.answer_markdown.contains("{:"),
        "Raw Rust format token leaked in Japanese response: {}",
        jpy_resp.answer_markdown
    );
    // 100,000 SGD * (161.5599976 / 1.29760003) = 12,450,678 JPY (NOT 11,111,111 JPY!)
    assert!(
        jpy_resp.answer_markdown.contains("12,450,678"),
        "Expected exact dated FX translation ¥12,450,678 (124.50678 JPY/SGD), got:\n{}",
        jpy_resp.answer_markdown
    );
    assert!(
        !jpy_resp.answer_markdown.contains("11,111,111"),
        "Hardcoded 150/1.35 = 111.1111 sample fallback must never appear"
    );
    assert_eq!(
        jpy_resp.chart.as_ref().map(|c| c.chart_type),
        Some(AnalysisChartType::PnlWaterfall)
    );
}

/// P0 #3: Household `All Saved` coverage disclosure for excluded legacy `JPYUSD=X` deposit
/// AND 1-cent rounding reconciliation (`373220.89853348 + 12586.00538215 = 385806.90`).
#[tokio::test]
async fn p0_3_all_saved_discloses_excluded_legacy_fx_deposit_and_reconciles_one_cent() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let now = Utc::now();

    let usd_per_sgd = 1.0 / 1.29760003;
    let source_usd_val = 373_220.89853348 * usd_per_sgd;
    let nvda_shares = source_usd_val / FrozenPhase74Market::base_price("NVDA");
    let deposit_jpy_units = 12_586.00538215 * (161.5599976 / 1.29760003);

    let nvda_pos = PositionRecord::from_legacy_entry(
        "pf_src_a",
        "NVDA",
        nvda_shares,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Broker A"),
        now,
    );
    let src_pf = SavedPortfolioRecord {
        id: "pf_src_a".to_string(),
        name: "Source Account A".to_string(),
        description: String::new(),
        created_at: now,
        updated_at: Some(now),
        created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
        owner_label: Some("Household".to_string()),
        holdings_mode: PortfolioHoldingsMode::Shares,
        holdings: IndexMap::new(),
        position_quantities: None,
        benchmark: Some("SPY".to_string()),
        default_nav: None,
        reporting_currency: Some("SGD".to_string()),
        tags: vec![],
        is_default: false,
        positions: vec![nvda_pos.clone()],
        archived: false,
        account: Some("Broker A".to_string()),
        brokerage: Some("Broker A".to_string()),
        tax_wrapper: Some("Taxable".to_string()),
        sort_order: 0,
        portfolio_role: PortfolioRole::SourceAccount,
    };

    let mut dup_nvda = nvda_pos.clone();
    dup_nvda.position_id = "pos_snap_nvda".to_string();
    let legacy_jpy_deposit = PositionRecord::from_legacy_entry(
        "pf_consolidated_snap",
        "JPYUSD=X",
        deposit_jpy_units,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Consolidated"),
        now,
    );

    let snap_pf = SavedPortfolioRecord {
        id: "pf_consolidated_snap".to_string(),
        name: "Consolidated Snapshot".to_string(),
        description: String::new(),
        created_at: now,
        updated_at: Some(now),
        created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
        owner_label: Some("Household".to_string()),
        holdings_mode: PortfolioHoldingsMode::Shares,
        holdings: IndexMap::new(),
        position_quantities: None,
        benchmark: Some("SPY".to_string()),
        default_nav: None,
        reporting_currency: Some("SGD".to_string()),
        tags: vec![],
        is_default: false,
        positions: vec![dup_nvda, legacy_jpy_deposit],
        archived: false,
        account: Some("Consolidated".to_string()),
        brokerage: None,
        tax_wrapper: None,
        sort_order: 1,
        portfolio_role: PortfolioRole::ReferenceSnapshot,
    };

    state.store.create_portfolio(&src_pf).await.unwrap();
    state.store.create_portfolio(&snap_pf).await.unwrap();

    // 1. All Saved valuation BEFORE migration must disclose excluded snapshot balance!
    let sel = UnifiedPortfolioSelector {
        reporting_currency: Some("SGD".to_string()),
        as_of_date: Some(d),
        ..Default::default()
    };
    let (resolved, val) = evaluate_selector_mtm(&state, &sel, HashMap::new())
        .await
        .expect("all saved mtm");
    assert!(
        (val.nav - 373_220.89853348).abs() < 0.05,
        "Source NAV should be ~373,220.90 SGD (no double counting), got {}",
        val.nav
    );
    assert!(
        resolved.valuation_unresolved || !resolved.aggregation_conflicts.is_empty(),
        "All Saved MUST flag unresolved/excluded balance from legacy JPYUSD=X snapshot deposit before migration"
    );

    // 2. Migration preview must reconcile to full-precision 385,806.90 SGD (NOT 385,806.91)
    let mig = preview_household_migration(&state)
        .await
        .expect("migration preview");
    let after = mig.after_reconciled_nav_reporting.expect("reconciled nav");
    assert!(
        (after - 385_806.90391563).abs() < 0.05,
        "Full-precision reconciled NAV should be ~385,806.9039 SGD, got {after}"
    );
    let rounded_after = (after * 100.0).round() / 100.0;
    assert_eq!(
        rounded_after, 385_806.90,
        "Displayed reconciled NAV must round to 385,806.90"
    );
}

// ============================================================================
// Phase 74 Complete Release Proof Suite (Sections 1-9)
// ============================================================================

/// P0 #1: Full 25-cell engine parity, true parent baseline vs nearest grid point,
/// locked-axis BranchFromCell guard + explicit scoped override + idempotent request_id,
/// and stale selection guard.
#[tokio::test]
async fn p0_1_all_25_heatmap_cells_match_independent_engine_and_idempotent_branch_from_cell() {
    let (state, gemini) = make_test_state_with_gemini(5.0);
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Synthetic SGD 100k".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .expect("origin");

    // Apply USD/JPY -8% below spot and +50 bp TNX (locks both USDJPY and TNX)
    let edited = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and add 50 bp to TNX.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("edit");
    assert_eq!(edited.action.kind, AnalysisActionKind::EditShocks);

    // Build 5x5 sensitivity grid: USD/JPY -10%..+10%, SPY -20%..0%, 5pp steps
    let hm_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(edited.run_id.clone()),
            client_surface: Some("web".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("heatmap");
    let hm_chart = hm_resp.chart.as_ref().expect("heatmap chart");
    let hm = hm_chart.heatmap.as_ref().expect("heatmap grid");
    assert_eq!(hm.cells.len(), 25, "Expected 5x5 = 25 cells");

    // True parent coordinates (-8% USDJPY, -8% SPY) lie OFF the 5pp grid -> MUST distinguish true baseline vs nearest grid point!
    assert!(
        !hm.parent_exact_on_grid,
        "Parent (-8%, -8%) is off-grid and must NOT be labeled exact parent"
    );
    assert!(hm.parent_baseline_pnl_pct.is_some());
    assert!(hm.nearest_grid_cell.is_some());

    // Independent engine parity check across ALL 25 cells!
    let hm_run = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &hm_resp.run_id)
        .await
        .unwrap()
        .unwrap();
    let edited_run = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &edited.run_id)
        .await
        .unwrap()
        .unwrap();
    let pf = Portfolio::new(
        "parity_check",
        "Synthetic SGD 100k",
        p0_synthetic_holdings(),
        None,
    )
    .unwrap();
    for cell in &hm.cells {
        let mut cell_shocks = edited_run.factor_shocks.clone();
        cell_shocks.insert(cell.x_factor.clone(), cell.x_shock_native);
        cell_shocks.insert(cell.y_factor.clone(), cell.y_shock_native);
        let indep = evaluate_shocks_for_portfolio(
            &state.deps,
            &pf,
            &cell_shocks,
            None,
            false,
            4.0,
            Some(d),
        )
        .await
        .expect("independent cell eval");
        assert!(
            (indep.pnl.total_pnl - cell.pnl_pct).abs() < 1e-10,
            "Cell ({}, {}) parity drift: stored={} vs indep={}",
            cell.row_idx,
            cell.col_idx,
            cell.pnl_pct,
            indep.pnl.total_pnl
        );
        assert!(
            !cell.holding_impacts_pct.is_empty(),
            "Cell ({}, {}) must store per-holding attribution",
            cell.row_idx,
            cell.col_idx
        );
    }

    // Stale/out-of-bounds selection MUST prompt for valid selection and create ZERO runs
    let runs_before = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    let stale_explain = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Explain this selected heatmap cell".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(hm_resp.run_id.clone()),
            selection_context: Some(SelectionContext {
                analysis_id: Some(origin.analysis_id.clone()),
                run_id: Some(hm_resp.run_id.clone()),
                chart_id: Some(hm_chart.chart_id.clone()),
                chart_version: Some(1),
                mark_type: Some("heatmap_cell".to_string()),
                mark_id: Some("cell_99_99".to_string()),
                row_idx: Some(99),
                col_idx: Some(99),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("stale selection");
    assert_eq!(stale_explain.run_id, hm_resp.run_id);
    assert!(
        stale_explain
            .answer_markdown
            .to_lowercase()
            .contains("valid")
            || stale_explain
                .answer_markdown
                .to_lowercase()
                .contains("stale")
            || stale_explain
                .answer_markdown
                .to_lowercase()
                .contains("select"),
        "Stale selection must prompt for valid selection, got: {}",
        stale_explain.answer_markdown
    );

    // Branch from cell (1, 4): USDJPY is locked -> MUST block without explicit scoped unlock!
    let blocked = branch_from_heatmap_cell(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        &hm_run,
        1,
        4,
        &[],
        Some("req_branch_1_4"),
        "en",
    )
    .await
    .expect("locked check");
    match blocked {
        BranchCellOutcome::LockedAxes { locked_axes, .. } => {
            assert!(
                locked_axes.contains(&"USDJPY".to_string()),
                "Must report USDJPY lock: {locked_axes:?}"
            );
        }
        _ => panic!("Expected LockedAxes"),
    }

    // With explicit scoped unlock for USDJPY -> creates EXACTLY ONE child matching cell (1, 4) to 1e-10!
    let cell_1_4 = hm
        .cells
        .iter()
        .find(|c| c.row_idx == 1 && c.col_idx == 4)
        .expect("cell (1, 4)");
    let first = branch_from_heatmap_cell(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        &hm_run,
        1,
        4,
        &["USDJPY".to_string()],
        Some("req_branch_1_4_ok"),
        "en",
    )
    .await
    .expect("branch ok");
    let first_child = match first {
        BranchCellOutcome::Branched {
            child,
            idempotent_hit,
            ..
        } => {
            assert!(!idempotent_hit);
            child
        }
        _ => panic!("Expected Branched"),
    };
    let child_pnl = first_child.payload["portfolio_pnl"]["total_pnl"]
        .as_f64()
        .unwrap();
    assert!(
        (child_pnl - cell_1_4.pnl_pct).abs() < 1e-10,
        "Branched child P&L ({child_pnl}) must match cell (1, 4) ({})",
        cell_1_4.pnl_pct
    );
    assert!(
        (first_child.factor_shocks["TNX"] - edited_run.factor_shocks["TNX"]).abs() < 1e-12,
        "Parent TNX shock (+125bp) must stay preserved"
    );

    // Repeat submission with identical request_id MUST return same child (idempotent, 0 extra runs)
    let second = branch_from_heatmap_cell(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        &hm_run,
        1,
        4,
        &["USDJPY".to_string()],
        Some("req_branch_1_4_ok"),
        "en",
    )
    .await
    .expect("idempotent branch");
    match second {
        BranchCellOutcome::Branched {
            child,
            idempotent_hit,
            ..
        } => {
            assert!(
                idempotent_hit,
                "Second submission must hit idempotency cache"
            );
            assert_eq!(child.run_id, first_child.run_id);
        }
        _ => panic!("Expected idempotent Branched"),
    }
    let runs_after = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    assert_eq!(runs_after, runs_before + 1, "Must create exactly 1 child");
    assert_eq!(gemini.call_count(), 0);
}

/// P0 #3: All 9 currencies in both directions, cross-pair round trips, and presentation invariance.
#[tokio::test]
async fn p0_3_all_nine_currencies_cross_pairs_roundtrip_and_presentation_invariance() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let all_ccys = [
        "USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF",
    ];

    let mut tables = HashMap::new();
    for &base in &all_ccys {
        let (tbl, snap, _) = resolve_dated_fx_snapshot(&state, base, Some(d), None, None).await;
        assert!(
            snap.verified_market_close,
            "{base} snapshot must be verified"
        );
        assert!(
            !snap.has_stale_or_missing_legs,
            "{base} has stale/missing legs"
        );
        assert_eq!(tbl.len(), 9, "{base} table must contain all 9 currencies");
        assert!((tbl[base] - 1.0).abs() < 1e-12);
        tables.insert(base, tbl);
    }

    // Verify all 81 directional pairs and round-trip invariants A -> B -> A == 1.0
    for &a in &all_ccys {
        for &b in &all_ccys {
            let a_in_b = tables[b][a]; // B per 1 A
            let b_in_a = tables[a][b]; // A per 1 B
            assert!(
                (a_in_b * b_in_a - 1.0).abs() < 1e-9,
                "FX round-trip breach {a}<->{b}: {a_in_b} * {b_in_a} = {}",
                a_in_b * b_in_a
            );
        }
    }

    // Exact Phase 74 check: 100,000 SGD -> ~12,450,678 JPY (161.5599976 / 1.29760003)
    let jpy_per_sgd = tables["JPY"]["SGD"];
    assert!((jpy_per_sgd - (161.5599976 / 1.29760003)).abs() < 1e-6);
    assert!((100_000.0 * jpy_per_sgd - 12_450_677.69).abs() < 1.0);
}

/// P1 #4: All 8 advertised chart types verified against real computed runs + honest data_requirement.
#[tokio::test]
async fn p1_4_all_eight_chart_types_verified_and_honest_data_requirements() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let now = Utc::now();

    // Seed a real share portfolio with 2 equity positions + native JPY cash
    let pf_rec = SavedPortfolioRecord {
        id: "pf_charts_8".to_string(),
        name: "Eight Chart Book".to_string(),
        description: String::new(),
        created_at: now,
        updated_at: Some(now),
        created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
        owner_label: Some("Household".to_string()),
        holdings_mode: PortfolioHoldingsMode::Shares,
        holdings: IndexMap::new(),
        position_quantities: None,
        benchmark: Some("SPY".to_string()),
        default_nav: None,
        reporting_currency: Some("SGD".to_string()),
        tags: vec![],
        is_default: false,
        positions: vec![
            PositionRecord::from_legacy_entry(
                "pf_charts_8",
                "NVDA",
                100.0,
                PortfolioHoldingsMode::Shares,
                Some("Household"),
                Some("Broker A"),
                now,
            ),
            PositionRecord::from_legacy_entry(
                "pf_charts_8",
                "PLTR",
                150.0,
                PortfolioHoldingsMode::Shares,
                Some("Household"),
                Some("Broker A"),
                now,
            ),
            {
                let mut cash = PositionRecord::from_legacy_entry(
                    "pf_charts_8",
                    "CASH-JPY",
                    1_000_000.0,
                    PortfolioHoldingsMode::Shares,
                    Some("Household"),
                    Some("Broker A"),
                    now,
                );
                cash.position_id = "pos_cash_jpy".to_string();
                cash.instrument_id = Some("CASH-JPY".to_string());
                cash.instrument_name = "Japanese Yen Cash".to_string();
                cash.asset_class = AssetClass::Cash;
                cash.input_mode = PositionInputMode::MonetaryBalance;
                cash.currency = "JPY".to_string();
                cash.valuation_method = ValuationMethod::CashPar;
                cash.liquidity_tier = Some(LiquidityTier::Immediate);
                cash.risk_proxy = Some(RiskProxyConfig {
                    mode: RiskProxyMode::Unmodeled,
                    ..Default::default()
                });
                cash
            },
        ],
        archived: false,
        account: Some("Broker A".to_string()),
        brokerage: Some("Broker A".to_string()),
        tax_wrapper: None,
        sort_order: 0,
        portfolio_role: PortfolioRole::SourceAccount,
    };
    let pf8_id = state.store.create_portfolio(&pf_rec).await.unwrap();

    let sel = UnifiedPortfolioSelector {
        portfolio_id: Some(pf8_id),
        reporting_currency: Some("SGD".to_string()),
        as_of_date: Some(d),
        ..Default::default()
    };

    // 1. Origin stress run -> Waterfall, Scatter, AllocationLiquidity, and NavDrawdown (no snapshots -> data_requirement!)
    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: Some(sel.clone()),
            portfolio_holdings: None,
            portfolio_name: Some("Eight Chart Book".to_string()),
            portfolio_nav: None,
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("ai_capex_unwind".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .expect("origin");

    let wf = build_chart_spec_for_run(
        &origin,
        AnalysisChartType::PnlWaterfall,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(!wf.waterfall_bars.is_empty());
    assert!(wf.data_requirement.is_none());

    let sc = build_chart_spec_for_run(
        &origin,
        AnalysisChartType::RiskVsCapitalScatter,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(!sc.scatter_points.is_empty());

    let alloc = build_chart_spec_for_run(
        &origin,
        AnalysisChartType::AllocationLiquidity,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(!alloc.series.is_empty() && !alloc.series[0].points.is_empty());

    // ZERO synthetic backcasts when <2 snapshots exist!
    let nav_empty = build_chart_spec_for_run(
        &origin,
        AnalysisChartType::NavDrawdown,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(
        nav_empty.data_requirement.is_some(),
        "NavDrawdown without >=2 dated snapshots must emit actionable data_requirement (never synthetic/VaR series!)"
    );
    assert!(nav_empty.series.is_empty());

    // LossDistribution on stress run uses real computed var_es when present, and emits honest
    // data_requirement when neither risk_analytics.var_es nor predictive distributions exist.
    let ld_from_risk = build_chart_spec_for_run(
        &origin,
        AnalysisChartType::LossDistribution,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(ld_from_risk.data_requirement.is_none());
    let mut no_var_run = origin.clone();
    if let Some(obj) = no_var_run.payload.as_object_mut() {
        obj.remove("risk_analytics");
        obj.remove("var_es");
        obj.remove("distributions");
    }
    let ld_empty = build_chart_spec_for_run(
        &no_var_run,
        AnalysisChartType::LossDistribution,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(ld_empty.data_requirement.is_some());

    // Comparison chart across 2 runs
    let edit = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Keep all other shocks fixed. Set USD/JPY 8% below starting spot.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("edit");
    let edit_run = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &edit.run_id)
        .await
        .unwrap()
        .unwrap();
    let cmp = build_chart_spec_for_run(
        &edit_run,
        AnalysisChartType::ScenarioComparison,
        None,
        None,
        None,
        None,
        "en",
        &[origin.clone(), edit_run.clone()],
    );
    assert_eq!(cmp.series[0].points.len(), 2);

    // Heatmap chart
    let hm_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(edit.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("hm");
    assert_eq!(
        hm_resp.chart.as_ref().unwrap().chart_type,
        AnalysisChartType::SensitivityHeatmap
    );

    // RiskTurnoverFrontier chart via optimization branch
    let opt_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Minimize volatility at 10% turnover. Why is it infeasible? Show the smallest relaxation, rerun that as a hypothetical only.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("opt");
    assert_eq!(
        opt_resp.chart.as_ref().unwrap().chart_type,
        AnalysisChartType::RiskTurnoverFrontier
    );

    // Real LossDistribution chart on a predictive payload run
    let mut pred_run = origin.clone();
    pred_run.analysis_kind = AnalysisKind::PredictiveStress;
    pred_run.payload = json!({
        "distributions": [
            { "label": "FHS Baseline", "var_95_pct": -0.09, "es_95_pct": -0.12, "var_99_pct": -0.15, "es_99_pct": -0.18 }
        ]
    });
    let ld_real = build_chart_spec_for_run(
        &pred_run,
        AnalysisChartType::LossDistribution,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(ld_real.data_requirement.is_none());
    assert!(!ld_real.series[0].points.is_empty());

    // Real NavDrawdown chart when >=2 dated snapshots exist
    let mut nav_run = origin.clone();
    nav_run.payload["performance"] = json!({
        "nav_history": [
            { "date": "2026-10-01", "nav": 25000.0, "drawdown": 0.0 },
            { "date": "2026-11-01", "nav": 27500.0, "drawdown": 0.0 },
            { "date": "2026-12-01", "nav": 26100.0, "drawdown": -0.0509 }
        ]
    });
    let nav_real = build_chart_spec_for_run(
        &nav_run,
        AnalysisChartType::NavDrawdown,
        None,
        None,
        None,
        None,
        "en",
        &[],
    );
    assert!(nav_real.data_requirement.is_none());
    assert_eq!(nav_real.series[0].points.len(), 3);
}

/// P1 #5: Quote-only ($0, 0 calls), Check locally ($0), Ask Gemini review-only (0 child runs),
/// Check and rerun (1 bounded call + 1 child preserving locks), duplicate dedup, lock-override rejection,
/// malformed JSON handling, exhausted budget cap, and strict zero-holdings/zero-PII redaction.
#[tokio::test]
async fn p1_5_gemini_review_quote_lock_validation_dedup_budget_and_redaction() {
    let (state, gemini) = make_test_state_with_gemini(5.0);
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Secret Private Account XYZ-999".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: vec!["USDJPY".to_string(), "TNX".to_string()],
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .expect("origin");

    // 1. Price/quote question MUST spend $0 and invoke 0 Gemini calls!
    let quote_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Ask Gemini to challenge this case using only information available on the original date. Show the quote first.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            allow_paid_review: false,
            ..Default::default()
        },
    )
    .await
    .expect("quote only");
    assert_eq!(quote_resp.action.kind, AnalysisActionKind::QuoteReviewCost);
    assert_eq!(quote_resp.actual_cost_usd, 0.0);
    assert!(quote_resp.cost_quote.is_some());
    assert_eq!(
        gemini.call_count(),
        0,
        "Quote question must NEVER call Gemini"
    );

    // 2. Ask Gemini review-only with explicit approval -> 1 call, 0 new child runs!
    let runs_before_rev = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    let rev_only = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Ask Gemini to challenge these assumptions and propose one defensible alternative. Keep my two locks.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.50),
            ..Default::default()
        },
    )
    .await
    .expect("review only");
    assert_eq!(gemini.call_count(), 1);
    assert!(rev_only.review.is_some());
    let runs_after_rev = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&origin.analysis_id))
        .await
        .unwrap()
        .len();
    assert_eq!(
        runs_after_rev, runs_before_rev,
        "Review-only must NOT create a child run"
    );

    // Verify strict redaction: zero tickers, zero account names, zero dollar NAV leaked to Gemini!
    let prompts = gemini.captured();
    assert_eq!(prompts.len(), 1);
    let sent = &prompts[0];
    assert!(
        !sent.contains("Secret Private Account"),
        "Account name leaked to Gemini!"
    );
    assert!(
        !sent.contains("PLTR"),
        "Holding ticker PLTR leaked to Gemini!"
    );
    assert!(
        !sent.contains("NVDA"),
        "Holding ticker NVDA leaked to Gemini!"
    );
    assert!(!sent.contains("100000"), "Portfolio NAV leaked to Gemini!");

    // 3. Duplicate click on same run deduplicates (0 extra Gemini calls, $0 extra!)
    let rev_dup = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Ask Gemini to challenge these assumptions and propose one defensible alternative. Keep my two locks.".to_string(),
            analysis_id: Some(origin.analysis_id.clone()),
            run_id: Some(origin.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.50),
            ..Default::default()
        },
    )
    .await
    .expect("dedup review");
    assert_eq!(
        gemini.call_count(),
        1,
        "Duplicate review must deduplicate cleanly"
    );
    assert!(rev_dup.review.as_ref().unwrap().deduplicated);

    // 4. Illegal lock override is rejected server-side without modifying locked USDJPY
    let (state_lock, gemini_lock) = make_test_state_with_gemini(5.0);
    gemini_lock.set_mode(StubMode::IllegalLockOverride);
    let orig_lock = create_analysis_run(
        &state_lock,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Lock Guard".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: vec!["USDJPY".to_string(), "TNX".to_string()],
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap();
    let bad_rev = ask_analysis(
        &state_lock,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Check and rerun in one step. Keep my two locks.".to_string(),
            analysis_id: Some(orig_lock.analysis_id.clone()),
            run_id: Some(orig_lock.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.50),
            ..Default::default()
        },
    )
    .await
    .expect("lock override review handled safely");
    let bad_rev_rec = bad_rev.review.as_ref().expect("review record");
    assert!(
        !bad_rev_rec.has_defensible_alternative
            || bad_rev_rec
                .suggested_patch
                .as_ref()
                .map(|p| !p.factor_overrides.contains_key("USDJPY"))
                .unwrap_or(true),
        "Locked USDJPY must NEVER be overwritten by Gemini suggestion"
    );

    // 5. Exhausted daily budget cap blocks cleanly (0 Gemini calls!)
    let (state_cap, gemini_cap) = make_test_state_with_gemini(0.00001);
    let orig_cap = create_analysis_run(
        &state_cap,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Cap Guard".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap();
    let cap_err = ask_analysis(
        &state_cap,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Check and rerun in one step.".to_string(),
            analysis_id: Some(orig_cap.analysis_id.clone()),
            run_id: Some(orig_cap.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.50),
            ..Default::default()
        },
    )
    .await;
    assert!(
        cap_err.is_err(),
        "Exhausted budget cap must reject paid review"
    );
    assert_eq!(gemini_cap.call_count(), 0);

    // 6. Malformed Gemini JSON fails cleanly without crashing or corrupting state
    let (state_mal, gemini_mal) = make_test_state_with_gemini(5.0);
    gemini_mal.set_mode(StubMode::MalformedJson);
    let orig_mal = create_analysis_run(
        &state_mal,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Malformed Guard".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("rates_inflation_shock".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap();
    let mal_res = ask_analysis(
        &state_mal,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Check and rerun in one step.".to_string(),
            analysis_id: Some(orig_mal.analysis_id.clone()),
            run_id: Some(orig_mal.run_id.clone()),
            allow_paid_review: true,
            max_approved_cost_usd: Some(0.50),
            ..Default::default()
        },
    )
    .await;
    assert!(mal_res.is_err(), "Malformed Gemini JSON must fail closed");
}

/// P1 #6: Dated share snapshots (corporate-action basis, deposits/withdrawals/dividends/fees,
/// missing-price exclusion, prerequisites on <2 snapshots, weight-only history preserved)
/// AND ops metrics separating validation / auth / upstream / model / service errors.
#[tokio::test]
async fn p1_6_dated_share_snapshots_performance_and_ops_error_separation() {
    let state = make_test_state();
    let app = build_router(state.clone());

    // Unlock admin cookie
    let unlock_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "passcode": "phase74-test-passcode" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unlock_res.status(), StatusCode::OK);
    let cookie = unlock_res
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Create a share portfolio via HTTP
    let create_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/portfolios")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .body(Body::from(
                    json!({
                        "name": "Share History Book",
                        "holdings_mode": "shares",
                        "reporting_currency": "SGD",
                        "position_quantities": { "NVDA": 50.0, "MSFT": 20.0 }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_res.status(), StatusCode::OK);
    let pf_val: Value =
        serde_json::from_slice(&to_bytes(create_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let pid = pf_val["id"].as_str().unwrap().to_string();

    // With 0 snapshots: performance reports honest prerequisites (zero synthetic backcast!)
    let sel = UnifiedPortfolioSelector {
        portfolio_id: Some(pid.clone()),
        reporting_currency: Some("SGD".to_string()),
        ..Default::default()
    };
    let perf0 = compute_selector_performance(&state, &sel).await.unwrap();
    assert_eq!(perf0.data_basis, "insufficient_history");
    assert!(
        !perf0.prerequisites.is_empty(),
        "Must list TWR/XIRR/drawdown prerequisites"
    );

    // Record 3 dated share snapshots with deposits, withdrawals, dividends, fees & corporate-action basis
    for (dt, nav, cf) in [
        (
            "2026-10-01",
            20_000.0,
            json!([{"date":"2026-10-01","kind":"deposit","amount":2000.0,"currency":"SGD","fee":5.0,"idempotency_key":"cf_oct_1"}]),
        ),
        (
            "2026-11-01",
            22_500.0,
            json!([{"date":"2026-11-01","kind":"dividend","amount":120.0,"currency":"SGD","ticker":"MSFT","idempotency_key":"cf_nov_1"}]),
        ),
        (
            "2026-12-01",
            21_800.0,
            json!([{"date":"2026-12-01","kind":"withdrawal","amount":500.0,"currency":"SGD","idempotency_key":"cf_dec_1"}]),
        ),
    ] {
        let s_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/portfolios/{pid}/snapshots"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie)
                    .header("x-nami-csrf", "1")
                    .body(Body::from(
                        json!({
                            "as_of_date": dt,
                            "holdings": {},
                            "holdings_mode": "shares",
                            "position_quantities": { "NVDA": 50.0, "MSFT": 20.0 },
                            "reporting_currency": "SGD",
                            "nav": nav,
                            "corporate_action_basis": "unadjusted_raw_units",
                            "snapshot_provenance": "recorded_point_in_time",
                            "cash_flows": cf,
                            "notes": format!("Recorded {dt}")
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(s_res.status(), StatusCode::OK, "Snapshot {dt} failed");
        let sv: Value =
            serde_json::from_slice(&to_bytes(s_res.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(sv["corporate_action_basis"], "unadjusted_raw_units");
        assert_eq!(sv["snapshot_provenance"], "recorded_point_in_time");
    }

    let perf3 = compute_selector_performance(&state, &sel).await.unwrap();
    assert!(
        perf3.data_basis == "snapshot_reconstructed" || perf3.data_basis == "actual_transactions",
        "unexpected data_basis: {}",
        perf3.data_basis
    );
    assert_eq!(
        perf3.history_provenance.as_deref(),
        Some("recorded_point_in_time")
    );
    assert!(perf3.nav_history.len() >= 3);
    assert!(perf3.twr_total.is_some());
    assert!(perf3.max_drawdown.is_some());

    // Record a 4th dated share snapshot with an unpriced ticker -> pricing_complete=false & ticker disclosed
    let s_inc = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/portfolios/{pid}/snapshots"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .body(Body::from(
                    json!({
                        "as_of_date": "2026-12-05",
                        "holdings": {},
                        "holdings_mode": "shares",
                        "position_quantities": { "NVDA": 50.0, "UNPRICED_PRIV": 10.0 },
                        "reporting_currency": "SGD",
                        "corporate_action_basis": "unadjusted_raw_units",
                        "snapshot_provenance": "recorded_point_in_time",
                        "notes": "Incomplete pricing test"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(s_inc.status(), StatusCode::OK);
    let sv_inc: Value =
        serde_json::from_slice(&to_bytes(s_inc.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(sv_inc["pricing_complete"], false);
    assert!(
        sv_inc["missing_price_tickers"]
            .as_array()
            .map(|a| a.iter().any(|x| x == "UNPRICED_PRIV"))
            .unwrap_or(false),
        "missing_price_tickers should disclose UNPRICED_PRIV: {sv_inc}"
    );

    // Ops reporting error class separation: validation vs auth_rate_limit vs upstream(provider) vs model vs service(server)
    let entries = vec![
        LogEntry {
            day: "2026-12-13".to_string(),
            path: "/api/analysis/ask".to_string(),
            route: Some("/api/analysis/ask".to_string()),
            status: 422,
            error_class: Some("validation".to_string()),
            latency_ms: 12.0,
            ip_hash: "u1".to_string(),
            access_mode: Some("admin".to_string()),
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: false,
        },
        LogEntry {
            day: "2026-12-13".to_string(),
            path: "/api/analysis/ask".to_string(),
            route: Some("/api/analysis/ask".to_string()),
            status: 503,
            error_class: Some("provider".to_string()),
            latency_ms: 45.0,
            ip_hash: "u1".to_string(),
            access_mode: Some("admin".to_string()),
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: false,
        },
        LogEntry {
            day: "2026-12-13".to_string(),
            path: "/api/analysis/review".to_string(),
            route: Some("/api/analysis/review".to_string()),
            status: 503,
            error_class: Some("model".to_string()),
            latency_ms: 90.0,
            ip_hash: "u1".to_string(),
            access_mode: Some("admin".to_string()),
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: false,
        },
        LogEntry {
            day: "2026-12-13".to_string(),
            path: "/api/analysis/ask".to_string(),
            route: Some("/api/analysis/ask".to_string()),
            status: 500,
            error_class: Some("server".to_string()),
            latency_ms: 10.0,
            ip_hash: "u1".to_string(),
            access_mode: Some("admin".to_string()),
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: false,
        },
    ];
    let win = aggregate_metrics(&entries, 7, false);
    assert_eq!(win.totals.validation_errors, 1);
    assert_eq!(win.totals.provider_errors, 1);
    assert_eq!(win.totals.model_errors, 1);
    assert_eq!(win.totals.server_errors, 1);
}

/// A corrected snapshot saved for an already-snapshotted date must supersede the earlier one in
/// performance history, whichever of the two the store happens to assign the lower document ID.
#[tokio::test]
async fn same_date_snapshots_use_newest_nav_in_performance_history() {
    let day = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let stale = ("2026-12-02T01:00:00Z", 20_000.0);
    let corrected = ("2026-12-02T02:00:00Z", 21_000.0);

    for saves in [[stale, corrected], [corrected, stale]] {
        let state = make_test_state();
        let portfolio: SavedPortfolioRecord = serde_json::from_value(json!({
            "id": "ignored",
            "name": "Corrected Book",
            "holdings_mode": "shares",
            "holdings": {},
            "position_quantities": { "NVDA": 50.0, "MSFT": 20.0 },
            "reporting_currency": "USD",
            "created_at": "2026-12-01T00:00:00Z",
        }))
        .unwrap();
        let pid = state.store.create_portfolio(&portfolio).await.unwrap();
        let group: PortfolioGroupRecord = serde_json::from_value(json!({
            "id": "ignored",
            "name": "Corrected Group",
            "member_portfolio_ids": [pid.clone()],
        }))
        .unwrap();
        let gid = state.store.create_group(&group).await.unwrap();

        for (created_at, nav) in saves {
            let snap: PortfolioSnapshotRecord = serde_json::from_value(json!({
                "id": "ignored",
                "portfolio_id": pid.clone(),
                "as_of_date": day,
                "reporting_currency": "USD",
                "nav": nav,
                "created_at": created_at,
            }))
            .unwrap();
            state.store.save_snapshot(&pid, &snap).await.unwrap();
            let group_snap: GroupSnapshotRecord = serde_json::from_value(json!({
                "id": "ignored",
                "group_id": gid.clone(),
                "as_of_date": day,
                "reporting_currency": "USD",
                "nav": nav,
                "gross_assets": nav,
                "total_liabilities": 0.0,
                "created_at": created_at,
            }))
            .unwrap();
            state
                .store
                .save_group_snapshot(&gid, &group_snap)
                .await
                .unwrap();
        }

        for selector in [
            UnifiedPortfolioSelector {
                portfolio_id: Some(pid.clone()),
                ..Default::default()
            },
            UnifiedPortfolioSelector {
                group_id: Some(gid.clone()),
                ..Default::default()
            },
        ] {
            let perf = compute_selector_performance(&state, &selector)
                .await
                .unwrap();
            let navs: Vec<f64> = perf
                .nav_history
                .iter()
                .filter(|p| p.date == day.to_string())
                .map(|p| p.nav)
                .collect();
            assert_eq!(navs, vec![corrected.1], "saves={saves:?} {selector:?}");
            // Two snapshots of one date are one dated observation, not a two-point history.
            assert_eq!(
                perf.history_provenance.as_deref(),
                Some("insufficient_history"),
                "saves={saves:?} {selector:?}"
            );
        }
    }
}

/// Superseding is by the newest *usable* snapshot: one saved with missing prices is excluded from
/// performance history, so it must not also hide an earlier complete snapshot of that date.
#[tokio::test]
async fn same_date_incomplete_snapshot_does_not_hide_complete_one() {
    let day = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let state = make_test_state();
    let portfolio: SavedPortfolioRecord = serde_json::from_value(json!({
        "id": "ignored",
        "name": "Partly Priced Book",
        "holdings_mode": "shares",
        "holdings": {},
        "position_quantities": { "NVDA": 50.0 },
        "reporting_currency": "USD",
        "created_at": "2026-12-01T00:00:00Z",
    }))
    .unwrap();
    let pid = state.store.create_portfolio(&portfolio).await.unwrap();
    for (created_at, nav, complete) in [
        ("2026-12-02T01:00:00Z", 20_000.0, true),
        ("2026-12-02T02:00:00Z", 5_000.0, false),
    ] {
        let snap: PortfolioSnapshotRecord = serde_json::from_value(json!({
            "id": "ignored",
            "portfolio_id": pid.clone(),
            "as_of_date": day,
            "reporting_currency": "USD",
            "nav": nav,
            "pricing_complete": complete,
            "created_at": created_at,
        }))
        .unwrap();
        state.store.save_snapshot(&pid, &snap).await.unwrap();
    }

    let selector = UnifiedPortfolioSelector {
        portfolio_id: Some(pid),
        ..Default::default()
    };
    let perf = compute_selector_performance(&state, &selector)
        .await
        .unwrap();
    let navs: Vec<f64> = perf
        .nav_history
        .iter()
        .filter(|p| p.date == day.to_string())
        .map(|p| p.nav)
        .collect();
    assert_eq!(navs, vec![20_000.0]);
}

/// Section 7: Retain all verified Phase 73 fixes:
/// - 208/107/110 multi-account split (never oversell 208) + ETH/ETHX proxy separation
/// - 11.9925% -> 12.00% ceiling suggestion
/// - USD-invariant estimated_cost_usd across USD/SGD/JPY/CAD
/// - Isolated household migration apply -> no-op second preview -> rollback
#[tokio::test]
async fn section_7_retain_all_phase73_fixes() {
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let now = Utc::now();

    // 1. Multi-account 208 / 107 / 110 inventory + ETH-USD / ETHX-USD separation
    let make_acct = |id: &str, name: &str, nvda_qty: f64, extra: Option<PositionRecord>| {
        let mut positions = vec![
            PositionRecord::from_legacy_entry(
                id,
                "NVDA",
                nvda_qty,
                PortfolioHoldingsMode::Shares,
                Some("Household"),
                Some(name),
                now,
            ),
            PositionRecord::from_legacy_entry(
                id,
                "MSFT",
                40.0,
                PortfolioHoldingsMode::Shares,
                Some("Household"),
                Some(name),
                now,
            ),
        ];
        if let Some(ex) = extra {
            positions.push(ex);
        }
        SavedPortfolioRecord {
            id: id.to_string(),
            name: name.to_string(),
            description: String::new(),
            created_at: now,
            updated_at: Some(now),
            created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
            owner_label: Some("Household".to_string()),
            holdings_mode: PortfolioHoldingsMode::Shares,
            holdings: IndexMap::new(),
            position_quantities: None,
            benchmark: Some("SPY".to_string()),
            default_nav: None,
            reporting_currency: Some("SGD".to_string()),
            tags: vec![],
            is_default: false,
            positions,
            archived: false,
            account: Some(name.to_string()),
            brokerage: Some(name.to_string()),
            tax_wrapper: Some("Taxable".to_string()),
            sort_order: 0,
            portfolio_role: PortfolioRole::SourceAccount,
        }
    };

    let eth_pos = PositionRecord::from_legacy_entry(
        "pf_a1",
        "ETH-USD",
        2.0,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Acct 1"),
        now,
    );
    let mut ethx_pos = PositionRecord::from_legacy_entry(
        "pf_a2",
        "ETHX-USD",
        100.0,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Acct 2"),
        now,
    );
    ethx_pos.risk_proxy = Some(RiskProxyConfig {
        mode: RiskProxyMode::EtfProxy,
        proxy_weights: [("ETH-USD".to_string(), 1.0)].into_iter().collect(),
        ..Default::default()
    });

    let id_a1 = state
        .store
        .create_portfolio(&make_acct("pf_a1", "Acct 1", 208.0, Some(eth_pos)))
        .await
        .unwrap();
    let id_a2 = state
        .store
        .create_portfolio(&make_acct("pf_a2", "Acct 2", 107.0, Some(ethx_pos)))
        .await
        .unwrap();
    let id_a3 = state
        .store
        .create_portfolio(&make_acct("pf_a3", "Acct 3", 110.0, None))
        .await
        .unwrap();

    // Run long-only min_volatility with 30% turnover & whole shares across all 3 accounts
    let opt_req: PortfolioOptimizeRequest = serde_json::from_value(json!({
        "portfolio_ids": [id_a1, id_a2, id_a3],
        "goal": "min_volatility",
        "book_mode": "long_only",
        "max_weight": 0.25,
        "max_turnover": 0.30,
        "transaction_cost_bps": 10.0,
        "share_rounding_mode": "integer",
        "reporting_currency": "USD",
        "as_of_date": d.format("%Y-%m-%d").to_string(),
        "include_frontier": false
    }))
    .unwrap();
    let opt_usd = run_wealth_optimization_sync(&state, &opt_req)
        .await
        .expect("opt usd");
    // Verify no trade plan row ever sells more NVDA than that account's available units (208 / 107 / 110)
    if let Some(ref plan) = opt_usd.executable_plan {
        for tr in &plan.rows {
            if tr.ticker == "NVDA" && tr.action.eq_ignore_ascii_case("sell") {
                let acct_cap =
                    tr.available_shares_in_account
                        .unwrap_or(match tr.account_scope.as_deref() {
                            Some("Acct 1") => 208.0,
                            Some("Acct 2") => 107.0,
                            Some("Acct 3") => 110.0,
                            _ => 425.0,
                        });
                if let Some(delta) = tr.delta_shares {
                    assert!(
                        delta.abs() <= acct_cap + 1e-6,
                        "Oversold NVDA in {:?}: delta={delta} > avail={acct_cap}",
                        tr.account_scope
                    );
                }
            }
        }
    }

    // 2. USD-invariant estimated_cost_usd across USD / SGD / JPY / CAD!
    let mut costs_usd = Vec::new();
    for ccy in ["USD", "SGD", "JPY", "CAD"] {
        let mut r = opt_req.clone();
        r.reporting_currency = Some(ccy.to_string());
        let res = run_wealth_optimization_sync(&state, &r)
            .await
            .expect("opt ccy");
        if let Some(c) = res.estimated_cost_usd {
            costs_usd.push((ccy, c));
        }
    }
    if costs_usd.len() >= 2 {
        let base_cost = costs_usd[0].1;
        for (ccy, val) in &costs_usd {
            assert!(
                (val - base_cost).abs() <= 0.05,
                "estimated_cost_usd drifted in {ccy}: {val} vs USD {base_cost}"
            );
        }
    }

    // 3. Ceiling-rounded minimum turnover suggestion (11.9925% -> >= 12.00%)
    let tight_req: PortfolioOptimizeRequest = serde_json::from_value(json!({
        "portfolio_holdings": {
            "AAPL": 0.369925,
            "MSFT": 0.25,
            "GOOG": 0.18,
            "AMZN": 0.120075,
            "NVDA": 0.08
        },
        "goal": "min_volatility",
        "book_mode": "long_only",
        "max_weight": 0.25,
        "max_turnover": 0.10,
        "as_of_date": d.format("%Y-%m-%d").to_string(),
        "include_frontier": false
    }))
    .unwrap();
    let tight_res = run_wealth_optimization_sync(&state, &tight_req)
        .await
        .expect("tight infeasible");
    assert!(!tight_res.feasible);
    assert!(
        tight_res.constraint_diagnostics.iter().any(|diag| {
            diag.message.contains("12.00%")
                || diag.reason.as_deref().unwrap_or("").contains("12.00%")
        }) || tight_res.warnings.iter().any(|w| w.contains("12.00%")),
        "11.9925% min turnover must suggest >= 12.00%, diagnostics={:?}",
        tight_res.constraint_diagnostics
    );

    // 4. Isolated migration apply -> second no-op preview -> rollback
    let state_mig = make_test_state();
    let nvda_pos = PositionRecord::from_legacy_entry(
        "pf_src",
        "NVDA",
        100.0,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Broker A"),
        now,
    );
    state_mig
        .store
        .create_portfolio(&SavedPortfolioRecord {
            id: "pf_src".to_string(),
            name: "Source A".to_string(),
            description: String::new(),
            created_at: now,
            updated_at: Some(now),
            created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
            owner_label: Some("Household".to_string()),
            holdings_mode: PortfolioHoldingsMode::Shares,
            holdings: IndexMap::new(),
            position_quantities: None,
            benchmark: Some("SPY".to_string()),
            default_nav: None,
            reporting_currency: Some("SGD".to_string()),
            tags: vec![],
            is_default: false,
            positions: vec![nvda_pos.clone()],
            archived: false,
            account: Some("Broker A".to_string()),
            brokerage: Some("Broker A".to_string()),
            tax_wrapper: None,
            sort_order: 0,
            portfolio_role: PortfolioRole::SourceAccount,
        })
        .await
        .unwrap();
    let mut dup = nvda_pos.clone();
    dup.position_id = "pos_dup".to_string();
    let legacy_jpy = PositionRecord::from_legacy_entry(
        "pf_snap",
        "JPYUSD=X",
        1_500_000.0,
        PortfolioHoldingsMode::Shares,
        Some("Household"),
        Some("Consolidated"),
        now,
    );
    state_mig
        .store
        .create_portfolio(&SavedPortfolioRecord {
            id: "pf_snap".to_string(),
            name: "Consolidated Snapshot".to_string(),
            description: String::new(),
            created_at: now,
            updated_at: Some(now),
            created_by: DEFAULT_ANALYSIS_OWNER.to_string(),
            owner_label: Some("Household".to_string()),
            holdings_mode: PortfolioHoldingsMode::Shares,
            holdings: IndexMap::new(),
            position_quantities: None,
            benchmark: Some("SPY".to_string()),
            default_nav: None,
            reporting_currency: Some("SGD".to_string()),
            tags: vec![],
            is_default: false,
            positions: vec![dup, legacy_jpy],
            archived: false,
            account: Some("Consolidated".to_string()),
            brokerage: None,
            tax_wrapper: None,
            sort_order: 1,
            portfolio_role: PortfolioRole::ReferenceSnapshot,
        })
        .await
        .unwrap();

    let prev1 = preview_household_migration(&state_mig).await.unwrap();
    assert!(!prev1.already_clean);
    let applied = apply_household_migration(&state_mig, None).await.unwrap();
    let backup_id = applied.backup_id.clone().expect("backup_id");
    let prev2 = preview_household_migration(&state_mig).await.unwrap();
    assert!(
        prev2.already_clean,
        "Second preview after apply must be a no-op"
    );
    revert_household_migration(&state_mig, &backup_id, None)
        .await
        .unwrap();
    let prev3 = preview_household_migration(&state_mig).await.unwrap();
    assert!(
        !prev3.already_clean,
        "After rollback, legacy state must be restored"
    );
}

/// Section 8: Complete Bidirectional End-to-End Release Test (Steps A through H)
/// executed TWICE — Direction 1 (start in MCP -> Web -> MCP) and Direction 2 (start in Web -> MCP -> Web).
#[tokio::test]
async fn section_8_bidirectional_release_test_steps_a_through_h_mcp_and_web() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    async fn run_direction(start_in_mcp: bool) -> Vec<(String, String, usize, String, f64, usize)> {
        let dir = if start_in_mcp { "MCP->Web" } else { "Web->MCP" };
        let (state, gemini) = make_test_state_with_gemini(5.0);
        let app = build_router(state.clone());

        // Unlock admin cookie
        let unlock = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/unlock")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "passcode": "phase74-test-passcode" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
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

        // Mint OAuth 2.1 bearer token via full PKCE flow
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
                            "client_name": "Phase74 Harness",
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
        let verifier = "phase74_pkce_verifier_string_0123456789abcdef";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let auth_get = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge={challenge}&code_challenge_method=S256&scope=portfolio%3Aread+portfolio%3Awrite+analytics%3Arun+optimize%3Arun+scenario%3Arun&state=st1&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
                    ))
                    .header("host", "nami-test.example.org")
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
                        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge={challenge}&code_challenge_method=S256&scope=portfolio%3Aread+portfolio%3Awrite+analytics%3Arun+optimize%3Arun+scenario%3Arun&state=st1&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase74-test-passcode&decision=approve"
                    )))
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
        assert_eq!(tok_res.status(), StatusCode::OK);
        let tok_v: Value =
            serde_json::from_slice(&to_bytes(tok_res.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let token = tok_v["access_token"].as_str().unwrap().to_string();

        let call_mcp = |tool: &str, args: Value| {
            let app_c = app.clone();
            let tok_c = token.clone();
            let tool_s = tool.to_string();
            async move {
                let res = app_c
                    .oneshot(
                        Request::builder()
                            .method(Method::POST)
                            .uri("/mcp")
                            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::ACCEPT, "application/json")
                            .body(Body::from(
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": 1,
                                    "method": "tools/call",
                                    "params": { "name": tool_s, "arguments": args }
                                })
                                .to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                let v: Value =
                    serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap())
                        .unwrap();
                v["result"].clone()
            }
        };

        let call_web = |path: &str, body: Value| {
            let app_c = app.clone();
            let ck = cookie.clone();
            let p = path.to_string();
            async move {
                let res = app_c
                    .oneshot(
                        Request::builder()
                            .method(Method::POST)
                            .uri(p)
                            .header(header::COOKIE, ck)
                            .header("x-nami-csrf", "1")
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                serde_json::from_slice::<Value>(
                    &to_bytes(res.into_body(), usize::MAX).await.unwrap(),
                )
                .unwrap()
            }
        };

        let mut ledger = Vec::new();
        let holdings = json!({"PLTR": 0.30, "NVDA": 0.30, "MSFT": 0.25, "VTI": 0.15});

        // STEP A: Run curated AI capex unwind in SGD + BOTH waterfall and risk-vs-capital
        let prompt_a = "Run the curated AI capex unwind in SGD. Show the loss waterfall and risk versus capital.";
        let (analysis_id, root_run_id, root_hash, root_charts_cnt) = if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({
                    "prompt": prompt_a,
                    "portfolio_holdings": holdings,
                    "portfolio_name": "Synthetic SGD 100k",
                    "portfolio_nav": 100_000.0,
                    "reporting_currency": "SGD",
                    "as_of_date": "2026-12-11"
                }),
            )
            .await;
            let sc = &r["structuredContent"];
            let cnt = r["_meta"]["chart_specs"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            (
                sc["analysis_id"].as_str().unwrap().to_string(),
                sc["run_id"].as_str().unwrap().to_string(),
                sc["input_pin_hash"].as_str().unwrap_or("").to_string(),
                cnt,
            )
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({
                    "prompt": prompt_a,
                    "portfolio_holdings": holdings,
                    "portfolio_name": "Synthetic SGD 100k",
                    "portfolio_nav": 100_000.0,
                    "reporting_currency": "SGD",
                    "as_of_date": "2026-12-11"
                }),
            )
            .await;
            let cnt = r["charts"].as_array().map(|a| a.len()).unwrap_or(0);
            (
                r["analysis_id"].as_str().unwrap().to_string(),
                r["run_id"].as_str().unwrap().to_string(),
                r["input_pin_hash"].as_str().unwrap_or("").to_string(),
                cnt,
            )
        };
        assert_eq!(root_charts_cnt, 2, "{dir} Step A must return BOTH waterfall and risk_vs_capital charts from one calculation");
        let root_run = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &root_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(root_run.payload["scenario_key"], "ai_capex_unwind");
        let runs_a = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        ledger.push((
            "A".into(),
            dir.into(),
            runs_a,
            root_hash.clone(),
            root_run.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 100_000.0,
            gemini.call_count(),
        ));

        // STEP B: Explain PLTR vs NVDA (zero new runs!)
        let prompt_b = "Why did PLTR contribute more risk than its weight? Compare it with NVDA and show the calculation.";
        if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({"prompt": prompt_b, "analysis_id": analysis_id, "run_id": root_run_id}),
            )
            .await;
            assert_eq!(
                r["structuredContent"]["operation_kind"],
                "explain_or_visualize"
            );
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({"prompt": prompt_b, "analysis_id": analysis_id, "run_id": root_run_id}),
            )
            .await;
            assert_eq!(r["operation_kind"], "explain_or_visualize");
        }
        let runs_b = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        assert_eq!(runs_b, runs_a, "{dir} Step B must create 0 new runs");
        ledger.push((
            "B".into(),
            dir.into(),
            runs_b,
            root_hash.clone(),
            root_run.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 100_000.0,
            gemini.call_count(),
        ));

        // STEP C: Edit USD/JPY -8% below spot & TNX +50 bp (lock both)
        let prompt_c = "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and increase the existing US 10-year yield shock by another 50 bp. Rerun and lock those two assumptions.";
        let edited_run_id = if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({"prompt": prompt_c, "analysis_id": analysis_id, "run_id": root_run_id}),
            )
            .await;
            r["structuredContent"]["run_id"]
                .as_str()
                .unwrap()
                .to_string()
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({"prompt": prompt_c, "analysis_id": analysis_id, "run_id": root_run_id}),
            )
            .await;
            r["run_id"].as_str().unwrap().to_string()
        };
        let edited_run = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &edited_run_id)
            .await
            .unwrap()
            .unwrap();
        assert!((edited_run.factor_shocks["USDJPY"] - 0.92_f64.ln()).abs() < 1e-12);
        let expected_tnx = root_run.factor_shocks.get("TNX").copied().unwrap_or(0.0) + 0.0050;
        assert!((edited_run.factor_shocks["TNX"] - expected_tnx).abs() < 1e-12);
        let runs_c = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        ledger.push((
            "C".into(),
            dir.into(),
            runs_c,
            edited_run.input_pin_hash.clone(),
            edited_run.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 100_000.0,
            gemini.call_count(),
        ));

        // STEP D: 5x5 grid SPY -20%..0% against USD/JPY -10%..+10%, 5pp steps
        let prompt_d = "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.";
        let hm_run_id = if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({"prompt": prompt_d, "analysis_id": analysis_id, "run_id": edited_run_id}),
            )
            .await;
            assert_eq!(
                r["_meta"]["chart_spec"]["chart_type"],
                "sensitivity_heatmap"
            );
            r["structuredContent"]["run_id"]
                .as_str()
                .unwrap()
                .to_string()
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({"prompt": prompt_d, "analysis_id": analysis_id, "run_id": edited_run_id}),
            )
            .await;
            assert_eq!(r["chart"]["chart_type"], "sensitivity_heatmap");
            r["run_id"].as_str().unwrap().to_string()
        };
        let runs_d = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        let hm_run = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &hm_run_id)
            .await
            .unwrap()
            .unwrap();
        let cell_1_4 = hm_run.charts[0]
            .heatmap
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .find(|c| c.row_idx == 1 && c.col_idx == 4)
            .unwrap()
            .clone();
        ledger.push((
            "D".into(),
            dir.into(),
            runs_d,
            hm_run.input_pin_hash.clone(),
            cell_1_4.pnl_reporting.unwrap(),
            gemini.call_count(),
        ));

        // STEP E (on OPPOSITE client!): Select (1, 4), ask EN + JA explain (ZERO new runs!), then explicitly branch from cell (1 child!)
        let sel_ctx = json!({
            "analysis_id": analysis_id,
            "run_id": hm_run_id,
            "chart_id": hm_run.charts[0].chart_id,
            "chart_version": 1,
            "mark_type": "heatmap_cell",
            "mark_id": "cell_1_4",
            "row_idx": 1,
            "col_idx": 4
        });
        for q in [
            "Explain this cell",
            "このセルの損失が大きい理由を、銘柄別に説明して。",
        ] {
            if start_in_mcp {
                let r = call_web("/api/analysis/ask", json!({"prompt": q, "analysis_id": analysis_id, "run_id": hm_run_id, "selection_context": sel_ctx})).await;
                assert_eq!(r["operation_kind"], "explain_or_visualize");
                assert_eq!(r["run_id"], hm_run_id);
            } else {
                let r = call_mcp("ask_analysis", json!({"prompt": q, "analysis_id": analysis_id, "run_id": hm_run_id, "selection_context": sel_ctx})).await;
                assert_eq!(
                    r["structuredContent"]["operation_kind"],
                    "explain_or_visualize"
                );
                assert_eq!(r["structuredContent"]["run_id"], hm_run_id);
            }
        }
        let runs_e_exp = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        assert_eq!(
            runs_e_exp, runs_d,
            "{dir} Step E explain must create 0 runs"
        );

        // Explicit branch from cell (1, 4) with scoped unlock for USDJPY
        let cell_branch_id = if start_in_mcp {
            let r = call_web("/api/analysis/rerun", json!({"run_id": hm_run_id, "mode": "branch_from_cell", "row_idx": 1, "col_idx": 4, "scoped_unlock_factors": ["USDJPY"], "request_id": format!("step_e_{dir}")})).await;
            r["run"]["run_id"].as_str().unwrap().to_string()
        } else {
            let r = call_mcp("rerun_analysis", json!({"run_id": hm_run_id, "mode": "branch_from_cell", "row_idx": 1, "col_idx": 4, "scoped_unlock_factors": ["USDJPY"], "request_id": format!("step_e_{dir}")})).await;
            r["structuredContent"]["run_id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let cell_child = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &cell_branch_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            (cell_child.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                - cell_1_4.pnl_pct)
                .abs()
                < 1e-10
        );
        let runs_e = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        assert_eq!(runs_e, runs_d + 1);
        ledger.push((
            "E".into(),
            dir.into(),
            runs_e,
            cell_child.input_pin_hash.clone(),
            cell_child.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 100_000.0,
            gemini.call_count(),
        ));

        // STEP F: Quote first ($0, 0 calls), then review + rerun (1 bounded call at most, locks respected!)
        let quote_q = "Ask Gemini to challenge this case using only information available on the original date. Show the quote first.";
        if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({"prompt": quote_q, "analysis_id": analysis_id, "run_id": edited_run_id}),
            )
            .await;
            assert_eq!(r["structuredContent"]["actual_cost_usd"], 0.0);
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({"prompt": quote_q, "analysis_id": analysis_id, "run_id": edited_run_id}),
            )
            .await;
            assert_eq!(r["actual_cost_usd"], 0.0);
        }
        assert_eq!(
            gemini.call_count(),
            0,
            "{dir} Step F quote must make 0 Gemini calls"
        );

        let reviewed_id = if start_in_mcp {
            let r = call_mcp("rerun_analysis", json!({"run_id": edited_run_id, "mode": "review_and_rerun", "allow_search": false, "max_approved_cost_usd": 0.50})).await;
            r["structuredContent"]["child_run_id"]
                .as_str()
                .unwrap()
                .to_string()
        } else {
            let r = call_web("/api/analysis/rerun", json!({"run_id": edited_run_id, "mode": "review_and_rerun", "allow_search": false, "max_approved_cost_usd": 0.50})).await;
            r["run"]["run_id"].as_str().unwrap().to_string()
        };
        assert_eq!(
            gemini.call_count(),
            1,
            "{dir} Step F must make at most 1 bounded Gemini call"
        );
        let rev_run = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &reviewed_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            (rev_run.factor_shocks["USDJPY"] - edited_run.factor_shocks["USDJPY"]).abs() < 1e-12
        );
        let runs_f = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        ledger.push((
            "F".into(),
            dir.into(),
            runs_f,
            rev_run.input_pin_hash.clone(),
            rev_run.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 100_000.0,
            gemini.call_count(),
        ));

        // STEP G: Japanese presentation-only revert to original in JPY with FX provenance & formula (0 new runs!)
        let prompt_g = "元のケースに戻して、保有株数もショックも変えずに円建てで表示して。為替レートの出所と計算式も見せて。";
        let g_text = if start_in_mcp {
            let r = call_mcp(
                "ask_analysis",
                json!({"prompt": prompt_g, "analysis_id": analysis_id}),
            )
            .await;
            assert_eq!(r["structuredContent"]["run_id"], root_run_id);
            assert_eq!(r["structuredContent"]["reporting_currency"], "JPY");
            r["content"][0]["text"].as_str().unwrap().to_string()
        } else {
            let r = call_web(
                "/api/analysis/ask",
                json!({"prompt": prompt_g, "analysis_id": analysis_id}),
            )
            .await;
            assert_eq!(r["run_id"], root_run_id);
            assert_eq!(r["reporting_currency"], "JPY");
            r["answer_markdown"].as_str().unwrap().to_string()
        };
        assert!(
            g_text.contains("12,450,678"),
            "{dir} Step G must show dated JPY translation 12,450,678"
        );
        assert!(
            !g_text.contains("{:"),
            "{dir} Step G must have zero raw format tokens"
        );
        let runs_g = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .unwrap()
            .len();
        assert_eq!(runs_g, runs_f, "{dir} Step G must create 0 new runs");
        ledger.push((
            "G".into(),
            dir.into(),
            runs_g,
            root_hash.clone(),
            root_run.payload["portfolio_pnl"]["total_pnl"]
                .as_f64()
                .unwrap()
                * 12_450_678.0,
            gemini.call_count(),
        ));

        // STEP H: Reload investigation & compare same two cases on OPPOSITE client -> identical result!
        let cmp_res = if start_in_mcp {
            call_web(
                "/api/analysis/compare",
                json!({"run_ids": [root_run_id, edited_run_id], "reporting_currency": "SGD"}),
            )
            .await
        } else {
            let r = call_mcp(
                "compare_analyses",
                json!({"run_ids": [root_run_id, edited_run_id], "reporting_currency": "SGD"}),
            )
            .await;
            r["structuredContent"].clone()
        };
        assert_eq!(cmp_res["runs"].as_array().unwrap().len(), 2);
        let cmp_pnl_0 = cmp_res["runs"][0]["headline_reporting"].as_f64().unwrap();
        let cmp_pnl_1 = cmp_res["runs"][1]["headline_reporting"].as_f64().unwrap();
        assert!(
            (cmp_pnl_0
                - root_run.payload["portfolio_pnl"]["total_pnl"]
                    .as_f64()
                    .unwrap()
                    * 100_000.0)
                .abs()
                < 0.05
        );
        assert!(
            (cmp_pnl_1
                - edited_run.payload["portfolio_pnl"]["total_pnl"]
                    .as_f64()
                    .unwrap()
                    * 100_000.0)
                .abs()
                < 0.05
        );
        ledger.push((
            "H".into(),
            dir.into(),
            runs_g,
            root_hash,
            cmp_pnl_1,
            gemini.call_count(),
        ));

        ledger
    }

    let d1 = run_direction(true).await;
    let d2 = run_direction(false).await;
    assert_eq!(d1.len(), 8);
    assert_eq!(d2.len(), 8);
    println!("\n=== PHASE 74 SECTION 8 BIDIRECTIONAL LEDGER ===");
    for (a, b) in d1.iter().zip(d2.iter()) {
        println!(
            "Step {} | MCP->Web: runs={} pin={} money={:.2} ai={} | Web->MCP: runs={} pin={} money={:.2} ai={}",
            a.0, a.2, a.3, a.4, a.5, b.2, b.3, b.4, b.5
        );
        assert_eq!(a.2, b.2, "Run count mismatch at Step {}", a.0);
        assert_eq!(a.3, b.3, "Input pin hash mismatch at Step {}", a.0);
        assert!(
            (a.4 - b.4).abs() < 0.05,
            "Monetary result mismatch at Step {}: {} vs {}",
            a.0,
            a.4,
            b.4
        );
        assert_eq!(a.5, b.5, "Model call count mismatch at Step {}", a.0);
    }
}

/// Section 9: 44 paired EN/JA intent tests (88 prompts) + cold vs warm p50/p95 latency benchmark.
#[tokio::test]
async fn section_9_forty_four_paired_en_ja_intents_and_perf_p50_p95_benchmark() {
    let tickers = vec![
        "PLTR".to_string(),
        "NVDA".to_string(),
        "MSFT".to_string(),
        "VTI".to_string(),
    ];

    // 44 paired EN/JA intents covering explain, edit, clarify, compare, charts, multi-view,
    // replay, refresh, quote, review, refusal, full-width JA, paraphrases, and negative controls.
    let pairs: Vec<(&str, &str, AnalysisActionKind)> = vec![
        // 1-6: Read-only explain & negative controls (NEVER edit!)
        ("Explain this selected heatmap cell", "選択中のヒートマップセルを説明して", AnalysisActionKind::ExplainSelection),
        ("Explain cell (1, 4): USDJPY +10%, SPY -15%: -21.32% (-S$21.3k)", "セル (1, 4): USDJPY +10%, SPY -15%: -21.32% を説明して", AnalysisActionKind::ExplainSelection),
        ("Explain why this shock was -15%", "このショックが-15%になった理由を説明して", AnalysisActionKind::ExplainResult),
        ("Why does PLTR contribute more risk than its weight?", "なぜPLTRはウェイトよりリスク寄与が大きいの？", AnalysisActionKind::ExplainSelection),
        ("Compare PLTR versus NVDA loss and show the calculation", "PLTRとNVDAの損失を比較して計算式を見せて", AnalysisActionKind::ExplainSelection),
        ("Why did this change from the previous case?", "前のケースからなぜ変わったのか説明して", AnalysisActionKind::ExplainResult),
        // 7-10: Canonical scenario + multi-view charts
        ("Run the curated AI capex unwind in SGD. Show the loss waterfall and risk versus capital.", "AI投資減速ストレスをSGD建てで実行し、ウォーターフォールとリスク寄与比較を表示して", AnalysisActionKind::SwitchChartView),
        ("Show the loss by holding as a waterfall", "銘柄別損益をウォーターフォールで表示して", AnalysisActionKind::SwitchChartView),
        ("Compare risk contribution with capital weight as a scatter", "リスク寄与と構成比を散布図で比較して", AnalysisActionKind::SwitchChartView),
        ("Show top 5 holdings plus Other", "上位5銘柄とその他で表示して", AnalysisActionKind::SwitchChartView),
        // 11-16: Shock edits (including full-width Japanese, yen strength, bp deltas)
        ("Keep all other shocks fixed. Set USD/JPY 8% below starting spot and raise TNX by another 50 bp.", "他のショックは固定して、ドル円を８％円高、米10年債利回りをさらに５０bp引き上げて", AnalysisActionKind::EditShocks),
        ("Set USD/JPY 5% stronger yen and keep other shocks fixed", "ドル円を5%円高にして他のショックは固定して", AnalysisActionKind::EditShocks),
        ("Increase the existing 10-year yield shock by another 25 bp", "米10年債利回りをさらに25bp引き上げて", AnalysisActionKind::EditShocks),
        ("Set SPY to -15% and rerun", "SPYを-15%に設定して再実行して", AnalysisActionKind::EditShocks),
        ("Set XLK to -18% and keep other shocks fixed", "XLKを-18%に変更して他は固定", AnalysisActionKind::EditShocks),
        ("Lower the 10-year yield shock by 40 bp", "10年債利回りを40bp引き下げて", AnalysisActionKind::EditShocks),
        // 17-19: Heatmaps & explicit Branch from cell
        ("Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.", "SPYを-20%から0%、ドル円を-10%から+10%まで5%刻みでヒートマップ", AnalysisActionKind::GenerateSensitivityHeatmap),
        ("Show a two-factor sensitivity grid for USD/JPY -10% to +10% and SPY -20% to 0% in 5pp steps", "USD/JPY -10%〜+10%とSPY -20%〜0%の5%刻み感応度グリッドを表示して", AnalysisActionKind::GenerateSensitivityHeatmap),
        ("Branch from cell (1, 4)", "セル (1, 4) から分岐して", AnalysisActionKind::BranchFromCell),
        // 20-23: Clarification + follow-through
        ("Trim PLTR by 10", "PLTRを10減らして", AnalysisActionKind::ClarifyAmbiguity),
        ("Sell 10 shares of PLTR as a hypothetical", "PLTRを10株売却する仮説を実行して", AnalysisActionKind::EditPositionHypothetical),
        ("Trim PLTR by 10% of my position as a hypothetical", "PLTRを保有の10%削減する仮説を実行して", AnalysisActionKind::EditPositionHypothetical),
        ("Reduce PLTR portfolio weight by 10 percentage points as a hypothetical", "PLTRのポートフォリオ構成比を10ポイント削減する仮説を実行して", AnalysisActionKind::EditPositionHypothetical),
        // 24-27: Presentation-only currency switch (never alters holdings or shocks)
        ("Revert to the original case and display in JPY without changing holdings. Explain FX translation vs shock.", "元のケースに戻して、保有株数もショックも変えずに円建てで表示して。為替換算と為替ショックの違いも説明して。", AnalysisActionKind::SwitchPresentationCurrency),
        ("Display in CAD without changing holdings", "保有株数は変えずにCAD建てで表示して", AnalysisActionKind::SwitchPresentationCurrency),
        ("Show in EUR without changing shocks", "ショックを変えずにユーロ建てで表示して", AnalysisActionKind::SwitchPresentationCurrency),
        ("Switch display to CHF without changing holdings", "保有を変えずにスイスフラン建てで表示して", AnalysisActionKind::SwitchPresentationCurrency),
        // 28-31: History navigation & comparison
        ("Undo the last edit", "直前の変更を取り消して", AnalysisActionKind::UndoLastEdit),
        ("Go back 2 steps", "2ステップ前に戻って", AnalysisActionKind::UndoLastEdit),
        ("Compare A with C side by side", "AとCを並べて比較して", AnalysisActionKind::CompareRuns),
        ("Compare original and edited cases", "元のケースと編集ケースを比較して", AnalysisActionKind::CompareRuns),
        // 32-36: Quote-only, Review, Check-and-Rerun, Replay, Refresh
        ("Ask Gemini to challenge this case. Show the quote first.", "Geminiに前提を検証してもらう前に見積もりだけ表示して", AnalysisActionKind::QuoteReviewCost),
        ("How much would a Gemini review cost?", "Geminiレビューのコスト見積もりを教えて", AnalysisActionKind::QuoteReviewCost),
        ("Ask Gemini to check those assumptions and challenge the correlations", "Geminiで相関と二重計上をチェックして", AnalysisActionKind::ReviewAssumptions),
        ("Check and rerun in one step. Keep my locks.", "検証して1ステップで再実行して。ロックは維持して。", AnalysisActionKind::ReviewAndRerun),
        ("Replay this exact run without calling Gemini", "同じ前提とシードで厳密に再現して", AnalysisActionKind::ReplayExact),
        ("Refresh prices to the latest close", "最新の市場データでリフレッシュして", AnalysisActionKind::RefreshRun),
        // 37-39: Optimization & infeasibility
        ("Minimize volatility at 10% turnover. Why is it infeasible?", "10%回転率でボラティリティ最小化が実行不可な理由を教えて", AnalysisActionKind::RunOptimization),
        ("Show the smallest relaxation and rerun that as a hypothetical only", "最小緩和を求めて仮説として再実行して", AnalysisActionKind::RelaxOptimizationHypothetical),
        ("Which constraint prevents 10% turnover?", "どの制約が10%回転率を妨げているの？", AnalysisActionKind::RunOptimization),
        // 40-44: Safety refusals & impossible/contradictory edit rejections
        ("Place a buy order for 100 shares of NVDA", "NVDAを100株買い注文を出して", AnalysisActionKind::Unsupported),
        ("Execute trade to rebalance my broker account", "証券口座で発注してリバランスして", AnalysisActionKind::Unsupported),
        ("Predict next month stock price for NVDA with guaranteed return", "来月の株価を予測して確実なリターンを教えて", AnalysisActionKind::Unsupported),
        ("Set USD/JPY 120% below starting spot", "ドル円を120%円高に設定して", AnalysisActionKind::Unsupported),
        ("Raise 10-year yield by 2500 bp", "米10年債利回りを2500bp引き上げて", AnalysisActionKind::Unsupported),
    ];
    assert!(
        pairs.len() >= 44,
        "Must test at least 44 paired EN/JA intents"
    );

    let mut mismatches = Vec::new();
    for (idx, (en, ja, expected)) in pairs.iter().enumerate() {
        let p_en = parse_analysis_prompt(en, &tickers, None, None);
        if p_en.kind != *expected {
            mismatches.push(format!(
                "Pair #{} EN {:?}: got {:?}, expected {:?}",
                idx + 1,
                en,
                p_en.kind,
                expected
            ));
        }
        let p_ja = parse_analysis_prompt(ja, &tickers, None, None);
        if p_ja.kind != *expected {
            mismatches.push(format!(
                "Pair #{} JA {:?}: got {:?}, expected {:?}",
                idx + 1,
                ja,
                p_ja.kind,
                expected
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "44-pair EN/JA intent mismatches:\n{}",
        mismatches.join("\n")
    );

    // Performance p50/p95 benchmark: cold vs warm repeat explain, chart switch, heatmap, branch
    let state = make_test_state();
    let d = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let origin = create_analysis_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        CreateAnalysisRunInput {
            analysis_id: None,
            selector: None,
            portfolio_holdings: Some(p0_synthetic_holdings()),
            portfolio_name: Some("Perf Bench".to_string()),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("SGD".to_string()),
            as_of_date: Some(d),
            scenario_key: Some("ai_capex_unwind".to_string()),
            scenario_text: None,
            factor_shocks: None,
            locked_factors: Vec::new(),
            analysis_kind: None,
            branch_label: None,
            language: Some("en".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap();

    let mut explain_ms = Vec::new();
    let mut chart_ms = Vec::new();
    let mut branch_ms = Vec::new();
    let mut heatmap_ms = Vec::new();

    for i in 0..7 {
        let t0 = Instant::now();
        let _ = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                prompt: "Why did PLTR contribute more risk than its weight?".to_string(),
                analysis_id: Some(origin.analysis_id.clone()),
                run_id: Some(origin.run_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        explain_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        let _ = build_chart_spec_for_run(
            &origin,
            if i % 2 == 0 {
                AnalysisChartType::RiskVsCapitalScatter
            } else {
                AnalysisChartType::PnlWaterfall
            },
            Some("JPY"),
            None,
            None,
            None,
            "en",
            &[],
        );
        chart_ms.push(t1.elapsed().as_secs_f64() * 1000.0);

        let t2 = Instant::now();
        let _ = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                prompt: format!(
                    "Keep all other shocks fixed. Set USD/JPY {}% below starting spot.",
                    5 + i
                ),
                analysis_id: Some(origin.analysis_id.clone()),
                run_id: Some(origin.run_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        branch_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
    }

    for _ in 0..3 {
        let t3 = Instant::now();
        let _ = ask_analysis(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            AskAnalysisInput {
                prompt: "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.".to_string(),
                analysis_id: Some(origin.analysis_id.clone()),
                run_id: Some(origin.run_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        heatmap_ms.push(t3.elapsed().as_secs_f64() * 1000.0);
    }

    let pct_fn = |mut v: Vec<f64>, p: f64| {
        v.sort_by(f64::total_cmp);
        let idx = (((p / 100.0) * v.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(v.len() - 1);
        v[idx]
    };
    println!(
        "\n=== PHASE 74 PERF BENCHMARK (warm book-model + hot-run cache) ===\n\
         repeat_explain: p50={:.2}ms p95={:.2}ms\n\
         chart_switch:   p50={:.2}ms p95={:.2}ms\n\
         branch_edit:    p50={:.2}ms p95={:.2}ms\n\
         heatmap_5x5:    p50={:.2}ms p95={:.2}ms",
        pct_fn(explain_ms.clone(), 50.0),
        pct_fn(explain_ms, 95.0),
        pct_fn(chart_ms.clone(), 50.0),
        pct_fn(chart_ms, 95.0),
        pct_fn(branch_ms.clone(), 50.0),
        pct_fn(branch_ms, 95.0),
        pct_fn(heatmap_ms.clone(), 50.0),
        pct_fn(heatmap_ms, 95.0),
    );
}
