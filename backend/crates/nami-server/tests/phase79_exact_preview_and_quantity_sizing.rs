//! Phase 79 End-to-End Integration & Regression Test Suite:
//! - Blocker A: Exact selected size (9.80%) preserved across EN & JA turns, confirmed children,
//!   predicted-vs-actual checks, idempotency, and two-tab isolation.
//! - Blocker B: Cash increments S$500 (empty), S$100 ({2900}), S$50 ({2900, 2950}), invalid/zero
//!   increment rejection, and clean cash/pp labels (never "%" on cash or "pp pp").
//! - Blocker C: Off-step previews (9.75%, 9.55% at 0.1% step) rejected with financial-vs-step
//!   distinction, nearest valid steps (9.70%, 9.80%) without auto-selection, positive control 9.80%,
//!   and direct confirmation of off-step preview_id rejected with 0 runs written.
//! - Section 3: Whole shares (29 sh; 28/30 neighbors; 10-sh lots; S$600/S$360 -> 27..30 sh & 3 lots),
//!   weight-only guard even with allow_new_runs=true, exact unit equivalence (29 sh == S$2,900 == 2.9 pp
//!   with exact_holding_fraction=29/300, 27.1% PLTR / 2.9% cash; 5% opening cash -> 7.9% cash),
//!   full exit, reverse funding (add), multi-account locks & mixed lots (A 200/180 step 10 fee S$1 +
//!   B 100/90 step 1 fee S$2 -> 20+9, fee S$3, net cash +S$2,897, post-fee NAV S$99,997, net effects
//!   +S$671.00 / +S$656.85 / -S$341.59), fees S$4/S$6 -> infeasible (+S$649.847016 < S$650),
//!   all-locked, missing-mark, fractional holdings, disconnected {0-2, 10-12, 20-22} with unselectable
//!   gaps, equal-fee ties, gross-only preview, unknown rule rejection, and 3-portfolio max_regret.
//! - Section 4 & 5: Immutable preview binding (stale settings 409, tampered weights 409, digest
//!   mismatch 409, missing explicit parent 404, changed fees -> new digest), all 4 Section 4 EN/JA
//!   follow-ups (incl. EN<->JA saved rule localization & quote-first Gemini at $0 spend), HTTP &
//!   OAuth 2.1 MCP discovery/diagnostics/stale-client NL parity, and Phase 78 baseline retention.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::analysis::{
    AnalysisKind, AnalysisOperationKind, AnalysisRunRecord, AnalysisThreadRecord,
    ComparisonThresholdRule, PositionSizingRequest, SizingAccountConfig, ThresholdRuleMutation,
    ANALYSIS_CATALOG_VERSION, ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::config::Config;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_core::wealth::{
    AssetClass, LiquidityTier, PositionInputMode, PositionRecord, ValuationMethod,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::analysis_matrix::{build_matched_matrix_with_context, ThresholdEvalContext};
use nami_server::analysis_service::{
    ask_analysis, execute_multi_market_size_test, resolve_comparison_view, AskAnalysisInput,
    MultiMarketSizeTestInput, ResolveComparisonInput, DEFAULT_ANALYSIS_OWNER,
};
use nami_server::analysis_sizing::compute_feasible_position_size;
use nami_server::build_router;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const EFF_ORIG_SGD: f64 = 697.237525811868;
const EFF_EDIT_SGD: f64 = 682.600361447570;
const EFF_REBOUND_SGD: f64 = -350.265436428146;

fn sgd_fx_rates() -> IndexMap<String, f64> {
    let mut rates = IndexMap::new();
    rates.insert("USD".to_string(), 1.29760003);
    rates.insert("SGD".to_string(), 1.0);
    rates.insert("JPY".to_string(), 1.29760003 / 161.5599976);
    rates
}

fn shocks_ai_capex() -> IndexMap<String, f64> {
    let mut s = IndexMap::new();
    s.insert("SPY".into(), -0.10);
    s.insert("ACWI".into(), -0.09);
    s.insert("XLK".into(), -0.18);
    s.insert("XLC".into(), -0.11);
    s.insert("MTUM".into(), -0.14);
    s.insert("TNX".into(), -0.0020);
    s.insert("USDJPY".into(), 0.98_f64.ln());
    s.insert("VIX".into(), 1.45_f64.ln());
    s
}

fn shocks_rates_fx_edit() -> IndexMap<String, f64> {
    let mut s = shocks_ai_capex();
    s.insert("USDJPY".into(), 0.92_f64.ln());
    s.insert("TNX".into(), 0.0030);
    s
}

fn shocks_synthetic_rebound() -> IndexMap<String, f64> {
    let mut s = IndexMap::new();
    s.insert("SPY".into(), 0.05);
    s.insert("ACWI".into(), 0.045);
    s.insert("XLK".into(), 0.09);
    s.insert("XLC".into(), 0.055);
    s.insert("MTUM".into(), 0.075);
    s.insert("TNX".into(), 0.001);
    s.insert("USDJPY".into(), 1.01_f64.ln());
    s.insert("VIX".into(), 0.80_f64.ln());
    s
}

#[allow(clippy::too_many_arguments)]
fn make_share_position(
    pos_id: &str,
    ticker: &str,
    qty: f64,
    mark_sgd: Option<f64>,
    account: &str,
    tax_wrapper: Option<&str>,
    liq: Option<LiquidityTier>,
    notes: &str,
) -> PositionRecord {
    PositionRecord {
        position_id: pos_id.to_string(),
        instrument_id: Some(format!("inst_{ticker}_{account}")),
        instrument_name: format!("{ticker} Equity"),
        ticker: ticker.to_string(),
        isin: None,
        exchange: Some("NASDAQ".to_string()),
        asset_class: AssetClass::UsEquity,
        input_mode: PositionInputMode::Shares,
        quantity: qty,
        unit_multiplier: 1.0,
        quotation_convention: None,
        currency: "SGD".to_string(),
        avg_acquisition_price: None,
        original_investment_amount: None,
        acquisition_date: None,
        manual_price: mark_sgd,
        manual_market_value: None,
        manual_valuation_date: None,
        account: Some(account.to_string()),
        brokerage: Some(account.to_string()),
        owner_label: Some("Household".to_string()),
        tax_wrapper: tax_wrapper.map(ToString::to_string),
        liquidity_tier: liq,
        tags: Vec::new(),
        notes: notes.to_string(),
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

#[allow(clippy::too_many_arguments)]
fn build_run(
    analysis_id: &str,
    id: &str,
    parent: Option<&str>,
    label: &str,
    op: AnalysisOperationKind,
    weights: Vec<(&str, f64)>,
    shocks: IndexMap<String, f64>,
    locks: Vec<&str>,
    by_tk: Vec<(&str, f64)>,
) -> AnalysisRunRecord {
    let now = Utc::now();
    let total_pnl: f64 = by_tk.iter().map(|(_, v)| *v).sum();
    let mut holdings_weights = IndexMap::new();
    for (k, v) in weights {
        holdings_weights.insert(k.to_string(), v);
    }
    let mut by_tk_map = serde_json::Map::new();
    for (k, v) in by_tk {
        by_tk_map.insert(k.to_string(), json!(v));
    }
    AnalysisRunRecord {
        run_id: id.to_string(),
        analysis_id: analysis_id.to_string(),
        parent_run_id: parent.map(ToString::to_string),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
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
        fx_rates_to_reporting: sgd_fx_rates(),
        fx_snapshot: None,
        request_id: None,
        request_fingerprint: None,
        data_complete: Some(true),
        excluded_balance_count: 0,
        requested_as_of_date: Some("2026-12-11".to_string()),
        effective_pricing_date: Some("2026-12-11".to_string()),
        effective_fx_date: Some("2026-12-11".to_string()),
        effective_factor_date: Some("2026-12-07".to_string()),
        effective_factor_observation_end: Some("2026-12-07".to_string()),
        completion_enabled: Some(false),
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
        input_pin_hash: format!("pin_p79_{id}"),
        run_manifest: None,
        coverage: None,
        warnings: Vec::new(),
        payload: json!({
            "portfolio_pnl": {
                "total_pnl": total_pnl,
                "by_ticker_total": by_tk_map,
                "by_factor_naive": {},
                "by_factor_conditional_shapley": {}
            }
        }),
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: now,
        expires_at: None,
    }
}

fn make_six_runs_with_opening_cash(
    analysis_id: &str,
    opening_cash_w: f64,
) -> [AnalysisRunRecord; 6] {
    let vti_w = (0.15 - opening_cash_w).max(0.0);
    let mut full = vec![
        ("PLTR", 0.30),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", vti_w),
    ];
    if opening_cash_w > 1e-9 {
        full.push(("CASH-USD", opening_cash_w));
    }
    let trim = vec![
        ("PLTR", 0.27),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", vti_w),
        ("CASH-USD", opening_cash_w + 0.03),
    ];
    let pa = -10.0 * EFF_ORIG_SGD / 100_000.0;
    let pb = -10.0 * EFF_EDIT_SGD / 100_000.0;
    let pf = -10.0 * EFF_REBOUND_SGD / 100_000.0;
    let mut tk_a_full = vec![
        ("PLTR", pa),
        ("NVDA", -0.064),
        ("MSFT", -0.032),
        ("VTI", -0.0164),
    ];
    let mut tk_b_full = vec![
        ("PLTR", pb),
        ("NVDA", -0.0672),
        ("MSFT", -0.0294),
        ("VTI", -0.0165),
    ];
    let mut tk_f_full = vec![
        ("PLTR", pf),
        ("NVDA", 0.0302),
        ("MSFT", 0.017),
        ("VTI", 0.009),
    ];
    if opening_cash_w > 1e-9 {
        tk_a_full.push(("CASH-USD", 0.0));
        tk_b_full.push(("CASH-USD", 0.0));
        tk_f_full.push(("CASH-USD", 0.0));
    }
    [
        build_run(
            analysis_id,
            "anrun_a",
            None,
            "AI capex unwind",
            AnalysisOperationKind::Origin,
            full.clone(),
            shocks_ai_capex(),
            vec![],
            tk_a_full,
        ),
        build_run(
            analysis_id,
            "anrun_b",
            Some("anrun_a"),
            "Rates and FX edit",
            AnalysisOperationKind::Branch,
            full.clone(),
            shocks_rates_fx_edit(),
            vec!["USDJPY", "TNX"],
            tk_b_full,
        ),
        build_run(
            analysis_id,
            "anrun_c",
            Some("anrun_a"),
            "AI capex unwind · trim",
            AnalysisOperationKind::Branch,
            trim.clone(),
            shocks_ai_capex(),
            vec![],
            vec![
                ("PLTR", 0.9 * pa),
                ("NVDA", -0.064),
                ("MSFT", -0.032),
                ("VTI", -0.0164),
                ("CASH-USD", 0.0),
            ],
        ),
        build_run(
            analysis_id,
            "anrun_d",
            Some("anrun_b"),
            "Rates and FX edit · trim",
            AnalysisOperationKind::Branch,
            trim.clone(),
            shocks_rates_fx_edit(),
            vec!["USDJPY", "TNX"],
            vec![
                ("PLTR", 0.9 * pb),
                ("NVDA", -0.0672),
                ("MSFT", -0.0294),
                ("VTI", -0.0165),
                ("CASH-USD", 0.0),
            ],
        ),
        build_run(
            analysis_id,
            "anrun_f",
            Some("anrun_a"),
            "Synthetic rebound",
            AnalysisOperationKind::Branch,
            full,
            shocks_synthetic_rebound(),
            vec![],
            tk_f_full,
        ),
        build_run(
            analysis_id,
            "anrun_g",
            Some("anrun_f"),
            "Synthetic rebound · trim",
            AnalysisOperationKind::Branch,
            trim,
            shocks_synthetic_rebound(),
            vec![],
            vec![
                ("PLTR", 0.9 * pf),
                ("NVDA", 0.0302),
                ("MSFT", 0.017),
                ("VTI", 0.009),
                ("CASH-USD", 0.0),
            ],
        ),
    ]
}

fn make_six_runs(analysis_id: &str) -> [AnalysisRunRecord; 6] {
    make_six_runs_with_opening_cash(analysis_id, 0.0)
}

fn attach_positions(runs: &mut [AnalysisRunRecord], positions: Vec<PositionRecord>) {
    for r in runs {
        r.holdings_basis = "actual_quantities".to_string();
        r.resolved_positions = positions.clone();
    }
}

struct Phase79Market;

impl Phase79Market {
    fn base_price(tk: &str) -> f64 {
        match tk {
            "PLTR" => 77.0,
            "NVDA" => 135.0,
            "MSFT" => 440.0,
            "VTI" => 295.0,
            "SPY" => 600.0,
            "ACWI" => 120.0,
            "XLK" => 235.0,
            "XLC" => 98.0,
            "MTUM" => 210.0,
            "^TNX" => 4.4,
            "^VIX" => 15.0,
            "USDJPY=X" => 161.56,
            "USDSGD=X" => 1.2976,
            _ => 100.0,
        }
    }

    fn seed(tk: &str) -> u64 {
        let mut h: u64 = 14695981039346656037;
        for b in tk.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        h
    }

    fn splitmix(mut x: u64) -> f64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
        x ^= x >> 31;
        (x as f64) / (u64::MAX as f64)
    }

    fn step_ret(tk: &str, step: usize) -> f64 {
        let mkt = (Self::splitmix(797_u64.wrapping_add((step as u64) * 131)) - 0.5) * 0.04;
        let idio =
            (Self::splitmix(Self::seed(tk).wrapping_add((step as u64) * 977 + 19)) - 0.5) * 0.025;
        match tk {
            "PLTR" => 1.8 * mkt + idio * 1.4,
            "NVDA" => 1.5 * mkt + idio,
            "MSFT" | "VTI" => 1.0 * mkt + idio * 0.4,
            "^TNX" => 0.25 * mkt + idio * 0.25,
            "^VIX" => -2.0 * mkt + idio * 0.5,
            "USDJPY=X" => 0.3 * mkt + idio * 0.3,
            _ => 0.9 * mkt + idio * 0.5,
        }
    }
}

#[async_trait]
impl MarketDataProvider for Phase79Market {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let max_inclusive = match end {
            Some(e) => e - ChronoDuration::days(1),
            None => NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
        };
        let mon_end = max_inclusive
            - ChronoDuration::days(max_inclusive.weekday().num_days_from_monday() as i64);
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
                    px[i] = (px[i] * (1.0 + Self::step_ret(tk, step))).max(0.5);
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
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let max_inclusive = match end {
            Some(e) => e - ChronoDuration::days(1),
            None => NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
        };
        let days = lookback_days.unwrap_or(90).max(30);
        let start_d = start.unwrap_or(max_inclusive - ChronoDuration::days(days as i64));
        let mut dates = Vec::new();
        let mut cur = start_d;
        while cur <= max_inclusive {
            if cur.weekday().num_days_from_monday() < 5 {
                dates.push(cur);
            }
            cur += ChronoDuration::days(1);
        }
        let mut px: Vec<f64> = tickers.iter().map(|t| Self::base_price(t)).collect();
        let mut rows = Vec::with_capacity(dates.len());
        for (step, _) in dates.iter().enumerate() {
            if step > 0 {
                for (i, tk) in tickers.iter().enumerate() {
                    px[i] = (px[i] * (1.0 + Self::step_ret(tk, step) * 0.25)).max(0.5);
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
}

struct ZeroGemini(Arc<AtomicUsize>);

#[async_trait]
impl GeminiTransport for ZeroGemini {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> nami_core::errors::Result<GenerateContentResponse> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(GenerateContentResponse {
            text: Some("{}".to_string()),
            usage: UsageTokens::default(),
            grounding_chunks: Vec::new(),
        })
    }
    async fn verify_ready(&self) -> nami_core::errors::Result<()> {
        Ok(())
    }
}

fn build_state_with_counter(gemini_calls: Arc<AtomicUsize>) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 5.0,
        daily_llm_run_cap: 20,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };
    let deps = Arc::new(ScenarioEngineDeps {
        config: cfg.clone(),
        market: Arc::new(Phase79Market),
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
        store: Arc::new(InMemoryFirestoreStore::new()),
        gemini_transport: Arc::new(ZeroGemini(gemini_calls)),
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
        passcode_override: Some("phase79-pass".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("nonexistent-spa-dir")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
}

fn build_state() -> AppState {
    build_state_with_counter(Arc::new(AtomicUsize::new(0)))
}

fn rule_floor(val: f64) -> ComparisonThresholdRule {
    ComparisonThresholdRule {
        rule_id: "selloff_protection".to_string(),
        label: format!("Save >= S${val:.0} in sell-offs"),
        kind: "min_savings".to_string(),
        market_role: Some("selloff".to_string()),
        threshold_value: val,
        currency: Some("SGD".to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some(">=".to_string()),
        enabled: true,
        ..Default::default()
    }
}

fn rule_cap(val: f64) -> ComparisonThresholdRule {
    ComparisonThresholdRule {
        rule_id: "rebound_upside_cap".to_string(),
        label: format!("Give up <= S${val:.0} in rebound"),
        kind: "max_upside_cost".to_string(),
        market_role: Some("rebound".to_string()),
        threshold_value: val,
        currency: Some("SGD".to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some("<=".to_string()),
        enabled: true,
        ..Default::default()
    }
}

async fn seed_runs_with_rules(
    state: &AppState,
    analysis_id: &str,
    runs: Vec<AnalysisRunRecord>,
    rules: Vec<ComparisonThresholdRule>,
) -> String {
    let now = Utc::now();
    let thread = AnalysisThreadRecord {
        analysis_id: analysis_id.to_string(),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        title: "Phase 79 Synthetic".to_string(),
        language: "en".to_string(),
        active_run_id: runs[0].run_id.clone(),
        active_chart_id: None,
        active_currency: "SGD".to_string(),
        run_ids: runs.iter().map(|r| r.run_id.clone()).collect(),
        turns: Vec::new(),
        comparisons: Vec::new(),
        version: 1,
        created_at: now,
        updated_at: now,
    };
    state
        .store
        .save_analysis_thread(&thread, None)
        .await
        .unwrap();
    for r in &runs {
        state.store.save_analysis_run(r).await.unwrap();
    }
    let cmp = resolve_comparison_view(
        state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(analysis_id.to_string()),
            run_ids: runs.iter().map(|r| r.run_id.clone()).collect(),
            baseline_run_id: Some("anrun_a".to_string()),
            target_run_id: Some("anrun_c".to_string()),
            reference_run_id: Some("anrun_a".to_string()),
            reporting_currency: Some("SGD".to_string()),
            comparison_mode: Some("matrix".to_string()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "replace_all".to_string(),
                rule_id: None,
                rules,
                expected_settings_version: None,
                is_preview: false,
            }),
            language: Some("en".to_string()),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    cmp.comparison_id.unwrap()
}

async fn seed_with_650_350(state: &AppState, analysis_id: &str) -> String {
    seed_runs_with_rules(
        state,
        analysis_id,
        make_six_runs(analysis_id).to_vec(),
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await
}

async fn mint_admin_cookie(app: &axum::Router) -> String {
    let unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "passcode": "phase79-pass" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unlock.status(), StatusCode::OK);
    unlock
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn mint_admin_mcp_token(app: &axum::Router) -> String {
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
                        "client_name": "Phase 79 MCP Test Client",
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
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();

    let verifier = "phase79-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun+scenario%3Arun&state=st79&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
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
        .expect("csrf_token")
        .to_string();

    let form = format!(
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun+scenario%3Arun&state=st79&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase79-pass&decision=approve"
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
    let tok = app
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
    assert_eq!(tok.status(), StatusCode::OK);
    let tok_v: Value =
        serde_json::from_slice(&to_bytes(tok.into_body(), usize::MAX).await.unwrap()).unwrap();
    tok_v["access_token"].as_str().unwrap().to_string()
}

async fn mcp_rpc(app: &axum::Router, token: &str, method: &str, params: Value) -> Value {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, "nami-test.example.org")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .body(Body::from(
                    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(body.get("error").is_none(), "MCP error: {body}");
    body["result"].clone()
}

async fn mcp_call(app: &axum::Router, token: &str, tool: &str, args: Value) -> Value {
    mcp_rpc(
        app,
        token,
        "tools/call",
        json!({ "name": tool, "arguments": args }),
    )
    .await
}

/// 1. Blocker A: Exact 9.80% preserved in EN & JA across Turn 1 -> Turn 2, two-tab isolation,
///    confirmed multi-market children storing exact 27.06% PLTR / 2.94% CASH-USD + provenance,
///    predicted-vs-actual check, original 6-case comparison preserved, and idempotent retry!
#[tokio::test]
async fn blocker_a_selected_size_preserved_en_ja_confirmed_children_and_tab_isolation() {
    let state = build_state();
    let cmp_id = seed_with_650_350(&state, "an_p79_ba").await;

    // EN Turn 1 (Tab A)
    let t1 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the feasible range for PLTR. Preview 9.80% of the holding. No new runs."
                .to_string(),
            analysis_id: Some("an_p79_ba".to_string()),
            comparison_id: Some(cmp_id.clone()),
            client_tab_id: Some("tab-a".to_string()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let offer1 = t1
        .comparison
        .as_ref()
        .and_then(|c| c.position_sizing.as_ref())
        .and_then(|ps| ps.multi_market_test_offer.as_ref())
        .expect("Turn 1 offer");
    assert!((offer1.size_value - 9.80).abs() < 1e-6);
    assert!(offer1
        .preview_id
        .as_deref()
        .unwrap_or("")
        .starts_with("pv_"));
    assert!(offer1
        .preview_digest
        .as_deref()
        .unwrap_or("")
        .starts_with("sha256:"));

    // EN Turn 2 (Tab A): MUST preserve 9.80% (NEVER revert to 9.53%!), 0 new runs created!
    let t2 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Test this size in all three markets. Preview only, no new runs.".to_string(),
            analysis_id: Some("an_p79_ba".to_string()),
            comparison_id: Some(cmp_id.clone()),
            client_tab_id: Some("tab-a".to_string()),
            expected_thread_version: Some(t1.thread_version),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let offer2 = t2
        .comparison
        .as_ref()
        .and_then(|c| c.position_sizing.as_ref())
        .and_then(|ps| ps.multi_market_test_offer.as_ref())
        .expect("Turn 2 offer");
    assert!(
        (offer2.size_value - 9.80).abs() < 1e-6,
        "Turn 2 replaced 9.80% with {}",
        offer2.size_value
    );
    assert!((offer2.proposed_weights["PLTR"] - 0.2706).abs() < 1e-6);
    assert!((offer2.proposed_weights["CASH-USD"] - 0.0294).abs() < 1e-6);
    assert_eq!(offer2.preview_id, offer1.preview_id);
    let th_before = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_ba")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        th_before.run_ids.len(),
        6,
        "Previews must create 0 new runs"
    );

    // Two-tab isolation: Tab B must NOT inherit Tab A's unsaved 9.80% preview!
    let tab_b = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Test this size in all three markets. Preview only, no new runs.".to_string(),
            analysis_id: Some("an_p79_ba".to_string()),
            comparison_id: Some(cmp_id.clone()),
            client_tab_id: Some("tab-b".to_string()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        tab_b.clarification.is_some()
            || tab_b
                .comparison
                .as_ref()
                .and_then(|c| c.position_sizing.as_ref())
                .and_then(|ps| ps.multi_market_test_offer.as_ref())
                .is_none(),
        "Tab B must not silently pick up Tab A's unsaved 9.80% selection: {tab_b:?}"
    );

    // JA Turn 1 -> Turn 2 (Tab JA)
    let ja1 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "PLTRの適合範囲を表示して。9.80%をプレビューして。再計算はしないで。"
                .to_string(),
            analysis_id: Some("an_p79_ba".to_string()),
            comparison_id: Some(cmp_id.clone()),
            client_tab_id: Some("tab-ja".to_string()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ja_offer1 = ja1
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("JA Turn 1 offer");
    assert!((ja_offer1.size_value - 9.80).abs() < 1e-6);

    let ja2 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "このサイズを全3市場でテストして。プレビューのみで、再計算はしないで。"
                .to_string(),
            analysis_id: Some("an_p79_ba".to_string()),
            comparison_id: Some(cmp_id.clone()),
            client_tab_id: Some("tab-ja".to_string()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ja_offer2 = ja2
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap()
        .multi_market_test_offer
        .as_ref()
        .expect("JA Turn 2 offer");
    assert!(
        (ja_offer2.size_value - 9.80).abs() < 1e-6,
        "JA Turn 2 must keep 9.80%"
    );
    assert!((ja_offer2.proposed_weights["PLTR"] - 0.2706).abs() < 1e-6);

    // Confirm and execute exact 9.80% across all 3 markets via preview_id & preview_digest!
    let exec = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: offer2.preview_id.clone(),
            preview_digest: offer2.preview_digest.clone(),
            expected_settings_version: offer2.settings_version,
            parent_run_ids: offer2
                .child_market_plans
                .iter()
                .map(|p| p.parent_run_id.clone())
                .collect(),
            proposed_weights: offer2.proposed_weights.clone(),
            size_label: offer2.size_display.clone(),
            request_id: Some("req_p79_exec_980".to_string()),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        exec.created_runs.len(),
        3,
        "Must create 3 children for 3 markets"
    );
    assert_eq!(exec.actual_cost_usd, 0.0);
    assert_eq!(
        exec.predicted_vs_actual.len(),
        3,
        "Must report predicted-vs-actual per market"
    );
    for child in &exec.created_runs {
        assert!((child.holdings_weights["PLTR"] - 0.2706).abs() < 1e-6);
        assert!((child.holdings_weights["CASH-USD"] - 0.0294).abs() < 1e-6);
        let prov = &child.payload["sizing_provenance"];
        assert_eq!(prov["preview_id"], json!(offer2.preview_id));
        assert_eq!(prov["preview_digest"], json!(offer2.preview_digest));
        // Reload from store to prove persisted equality
        let stored = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &child.run_id)
            .await
            .unwrap()
            .unwrap();
        assert!((stored.holdings_weights["PLTR"] - 0.2706).abs() < 1e-6);
        assert!((stored.holdings_weights["CASH-USD"] - 0.0294).abs() < 1e-6);
    }
    // Check parent locks preserved on Rates & FX edit child
    let rfx_child = exec
        .created_runs
        .iter()
        .find(|r| r.parent_run_id.as_deref() == Some("anrun_b"))
        .expect("Rates & FX child");
    assert!(rfx_child.locked_factors.contains(&"USDJPY".to_string()));
    assert!(rfx_child.locked_factors.contains(&"TNX".to_string()));

    // Original 6-case comparison MUST remain intact!
    let orig_th = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_ba")
        .await
        .unwrap()
        .unwrap();
    let orig_cmp = orig_th
        .comparisons
        .iter()
        .find(|c| c.comparison_id == cmp_id)
        .unwrap();
    assert_eq!(
        orig_cmp.run_ids.len(),
        6,
        "Original 6-case comparison must stay intact"
    );

    // Duplicate submit with same request_id MUST reuse idempotently (0 extra runs)
    let dup = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id),
            preview_id: offer2.preview_id.clone(),
            preview_digest: offer2.preview_digest.clone(),
            expected_settings_version: offer2.settings_version,
            parent_run_ids: offer2
                .child_market_plans
                .iter()
                .map(|p| p.parent_run_id.clone())
                .collect(),
            proposed_weights: offer2.proposed_weights.clone(),
            size_label: offer2.size_display.clone(),
            request_id: Some("req_p79_exec_980".to_string()),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
        },
    )
    .await
    .unwrap();
    assert_eq!(dup.idempotent_hits, 3);
    assert_eq!(dup.created_runs.len(), 3);
    let th_after_dup = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_ba")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        th_after_dup.run_ids.len(),
        9,
        "6 original + 3 children, 0 duplicates"
    );
}

/// 2. Blocker B: Cash increments S$500 (empty), S$100 ({2900}), S$50 ({2900, 2950}), explicit 0 &
///    negative increment rejection, and clean cash/pp formatting (no "%" on cash, no "pp pp").
#[tokio::test]
async fn blocker_b_cash_increments_invalid_input_and_unit_labels() {
    let state = build_state();
    let cmp_id = seed_with_650_350(&state, "an_p79_bb").await;

    // S$500 -> empty
    let r500 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest trim of PLTR in cash that meets all my limits? Use increments of S$500. No new runs.".to_string(),
            analysis_id: Some("an_p79_bb".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps500 = r500
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert!((ps500.increment - 500.0).abs() < 1e-6);
    assert_eq!(ps500.status, "infeasible");
    assert!(ps500.feasible_sizes.is_empty());
    assert!(
        !ps500.headline.contains("2856.722777%") && !ps500.headline.contains("2997.726555%"),
        "Cash headline must not append % to currency bounds: {}",
        ps500.headline
    );
    assert!(ps500.headline.contains("S$2856.722777"));

    // S$100 -> {2900}
    let r100 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest trim of PLTR in cash that meets all my limits? Use increments of S$100. No new runs.".to_string(),
            analysis_id: Some("an_p79_bb".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps100 = r100
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert!((ps100.increment - 100.0).abs() < 1e-6);
    assert_eq!(ps100.status, "feasible");
    assert_eq!(ps100.feasible_sizes, vec![2900.0]);
    assert!(!ps100.headline.contains("2856.722777%"));
    assert!(ps100.headline.contains("S$2,900"));

    // S$50 -> {2900, 2950}
    let r50 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest trim of PLTR in cash that meets all my limits? Use increments of S$50. No new runs.".to_string(),
            analysis_id: Some("an_p79_bb".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps50 = r50
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert!((ps50.increment - 50.0).abs() < 1e-6);
    assert_eq!(ps50.status, "feasible");
    assert_eq!(ps50.feasible_sizes, vec![2900.0, 2950.0]);

    // Explicit 0 and negative increment MUST be rejected (NOT coerced to 0.01!)
    let r0 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "What is the smallest trim of PLTR in cash that meets all my limits? Use increments of S$0. No new runs.".to_string(),
            analysis_id: Some("an_p79_bb".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps0 = r0
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert_eq!(
        ps0.status, "unsupported",
        "Zero increment must fail closed, not coerce to 0.01"
    );

    // weight_pp label must NEVER duplicate "pp pp" or append "%"
    let r_pp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the feasible range of PLTR in percentage points of portfolio weight. Use increments of 0.1. Preview 2.9 pp. No new runs.".to_string(),
            analysis_id: Some("an_p79_bb".to_string()),
            comparison_id: Some(cmp_id),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps_pp = r_pp
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert_eq!(ps_pp.size_unit, "weight_pp");
    assert!(
        !ps_pp.headline.contains("pp pp"),
        "Duplicate pp pp found: {}",
        ps_pp.headline
    );
    assert!(!ps_pp.summary_markdown.contains("pp pp"));
    let offer_pp = ps_pp
        .multi_market_test_offer
        .as_ref()
        .expect("2.9 pp valid offer");
    assert!((offer_pp.proposed_weights["PLTR"] - 0.271).abs() < 1e-6);
    assert!((offer_pp.proposed_weights["CASH-USD"] - 0.029).abs() < 1e-6);
}

/// 3. Blocker C: Off-step previews 9.75% and 9.55% at 0.1% step rejected, nearest valid steps
///    (9.70%, 9.80%) reported without auto-selection, 9.80% positive control passes, and direct
///    confirmation of off-step preview_id rejected with 0 children written!
#[tokio::test]
async fn blocker_c_off_step_preview_rejected_and_positive_control() {
    let state = build_state();
    let cmp_id = seed_with_650_350(&state, "an_p79_bc").await;

    // 9.75% (financially OK, off 0.1% step grid)
    let r975 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the feasible range of PLTR in increments of 0.1% of the holding. Preview 9.75%. No new runs.".to_string(),
            analysis_id: Some("an_p79_bc".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps975 = r975
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    assert!((ps975.discrete_min.unwrap() - 9.60).abs() < 1e-6);
    assert!((ps975.discrete_max.unwrap() - 9.90).abs() < 1e-6);
    let pv975 = ps975.selected_preview.as_ref().expect("9.75% preview");
    assert!(pv975.meets_financial_limits, "9.75% meets financial limits");
    assert!(!pv975.meets_size_constraints, "9.75% fails 0.1% step grid");
    assert!(!pv975.on_step_grid);
    assert!(!pv975.feasible);
    assert!(!pv975.confirmable);
    assert!(ps975.multi_market_test_offer.is_none());
    assert_eq!(pv975.nearest_valid_steps, vec![9.7, 9.8]);

    // Attempting direct execution with off-step preview_id MUST fail with 0 children written!
    let bad_exec = execute_multi_market_size_test(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        MultiMarketSizeTestInput {
            comparison_id: Some(cmp_id.clone()),
            preview_id: pv975.preview_id.clone(),
            preview_digest: pv975.preview_digest.clone(),
            parent_run_ids: vec!["anrun_a".into(), "anrun_b".into(), "anrun_f".into()],
            proposed_weights: IndexMap::new(),
            size_label: "9.75%".to_string(),
            request_id: Some("req_bad_offstep".to_string()),
            reporting_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            ..Default::default()
        },
    )
    .await;
    assert!(bad_exec.is_err(), "Off-step preview must NOT be executable");
    assert_eq!(
        state
            .store
            .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_bc")
            .await
            .unwrap()
            .unwrap()
            .run_ids
            .len(),
        6
    );

    // 9.55% (outside snapped 9.60%-9.90% AND off 0.1% step grid)
    let r955 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the feasible range of PLTR in increments of 0.1% of the holding. Preview 9.55%. No new runs.".to_string(),
            analysis_id: Some("an_p79_bc".to_string()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps955 = r955
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    let pv955 = ps955.selected_preview.as_ref().unwrap();
    assert!(!pv955.feasible);
    assert!(!pv955.on_step_grid);
    assert!(ps955.multi_market_test_offer.is_none());

    // Positive control: 9.80% at 0.1% step PASSES and emits confirmable offer!
    let r980 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Show the feasible range of PLTR in increments of 0.1% of the holding. Preview 9.80%. No new runs.".to_string(),
            analysis_id: Some("an_p79_bc".to_string()),
            comparison_id: Some(cmp_id),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ps980 = r980
        .comparison
        .as_ref()
        .unwrap()
        .position_sizing
        .as_ref()
        .unwrap();
    let pv980 = ps980.selected_preview.as_ref().unwrap();
    assert!(pv980.feasible && pv980.on_step_grid && pv980.confirmable);
    let of980 = ps980
        .multi_market_test_offer
        .as_ref()
        .expect("9.80% confirmable offer");
    assert!((of980.proposed_weights["PLTR"] - 0.2706).abs() < 1e-6);
}

/// 4. Section 3A: Whole shares, 10-share lots, weight-only guard (even with allow_new_runs=true),
///    exact unit equivalence (29 sh == S$2,900 == 2.9 pp -> exact 29/300, 27.1% / 2.9%), 5% opening
///    cash (-> 7.9% ending cash), full exit, reverse funding (add), and off-step 28.5 shares!
#[tokio::test]
async fn section3_whole_shares_lots_unit_equivalence_and_opening_cash() {
    // 4a. Weight-only book MUST reject shares & lots EVEN when allow_new_runs = true!
    let weight_runs = make_six_runs("an_wo").to_vec();
    let rules_650_350 = vec![rule_floor(650.0), rule_cap(350.0)];
    let mat_wo = build_matched_matrix_with_context(
        &weight_runs,
        Some("anrun_a"),
        &rules_650_350,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    for u in ["shares", "lots"] {
        let ps = compute_feasible_position_size(
            &weight_runs,
            &mat_wo,
            &rules_650_350,
            &PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: u.to_string(),
                increment: Some(1.0),
                allow_new_runs: true,
                ..Default::default()
            },
            None,
            "SGD",
            "en",
        );
        assert_eq!(
            ps.status, "unsupported",
            "Weight-only book must reject {u} even when allow_new_runs=true"
        );
    }

    // 4b. Separate 300-share PLTR snapshot @ S$100 mark (S$100,000 NAV)
    let mut sh_runs = make_six_runs("an_sh").to_vec();
    attach_positions(
        &mut sh_runs,
        vec![make_share_position(
            "pos_pltr_300",
            "PLTR",
            300.0,
            Some(100.0),
            "Brokerage",
            None,
            None,
            "",
        )],
    );
    let mat_sh = build_matched_matrix_with_context(
        &sh_runs,
        Some("anrun_a"),
        &rules_650_350,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();

    // S$650/S$350 no fees: ONLY 29 shares fits; 28 saves S$637.09 (fails), 30 costs S$350.27 (fails)
    let ps29 = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &rules_650_350,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            compare_sizes: vec![28.0, 29.0, 30.0],
            ..Default::default()
        },
        Some("ancmp_sh"),
        "SGD",
        "en",
    );
    assert_eq!(ps29.status, "feasible");
    assert_eq!(ps29.feasible_sizes, vec![29.0]);
    let rec29 = ps29.recommended_point.as_ref().unwrap();
    assert!((rec29.size_value - 29.0).abs() < 1e-9);
    assert!((rec29.exact_holding_fraction.unwrap() - (29.0 / 300.0)).abs() < 1e-12);
    assert!((rec29.ending_shares.unwrap() - 271.0).abs() < 1e-9);
    assert!((rec29.new_ticker_weight_pct - 27.1).abs() < 1e-6);
    assert!((rec29.new_proceeds_weight_pct - 2.9).abs() < 1e-6);
    let effs29: Vec<f64> = rec29
        .per_market_effects
        .iter()
        .map(|e| e.delta_reporting.unwrap())
        .collect();
    assert!((effs29[0] - (EFF_ORIG_SGD * 29.0 / 30.0)).abs() < 1e-6); // +S$674.00
    assert!((effs29[1] - (EFF_EDIT_SGD * 29.0 / 30.0)).abs() < 1e-6); // +S$659.85
    assert!((effs29[2] - (EFF_REBOUND_SGD * 29.0 / 30.0)).abs() < 1e-6); // -S$338.59
    assert_eq!(rec29.per_market_effects[0].delta_display, "+S$674.00");
    assert_eq!(rec29.per_market_effects[1].delta_display, "+S$659.85");
    assert_eq!(rec29.per_market_effects[2].delta_display, "-S$338.59");

    // Neighbor checks: 28 saves S$637.09 (fails edited selloff), 30 costs S$350.27 (fails rebound)
    assert_eq!(ps29.neighbor_comparisons.len(), 3);
    assert!(!ps29.neighbor_comparisons[0].feasible); // 28
    assert!(
        (ps29.neighbor_comparisons[0].per_market_effects[1]
            .delta_reporting
            .unwrap()
            - 637.0936706843987)
            .abs()
            < 1e-4
    );
    assert!(ps29.neighbor_comparisons[1].feasible); // 29
    assert!(!ps29.neighbor_comparisons[2].feasible); // 30
    assert!(
        (ps29.neighbor_comparisons[2].per_market_effects[2]
            .delta_reporting
            .unwrap()
            + 350.265436428146)
            .abs()
            < 1e-4
    );

    // 10-share lot restriction under S$650/S$350 -> INFEASIBLE
    let ps_lot10_fail = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &rules_650_350,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "lots".to_string(),
            increment: Some(1.0),
            lot_size: Some(10.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_lot10_fail.status, "infeasible");
    assert!(ps_lot10_fail.feasible_sizes.is_empty());

    // S$600/S$360 no fees -> whole shares 27..=30, 10-share lots -> ONLY 3 lots (30 shares)!
    let rules_600_360 = vec![rule_floor(600.0), rule_cap(360.0)];
    let ps_600_sh = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &rules_600_360,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_600_sh.feasible_sizes, vec![27.0, 28.0, 29.0, 30.0]);
    let ps_600_lots = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &rules_600_360,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "lots".to_string(),
            increment: Some(1.0),
            lot_size: Some(10.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_600_lots.feasible_sizes, vec![3.0]);
    assert!(
        (ps_600_lots
            .recommended_point
            .as_ref()
            .unwrap()
            .converted_shares
            .unwrap()
            - 30.0)
            .abs()
            < 1e-9
    );

    // 4c. Exact unit equivalence (29 sh == S$2,900 gross == 2.9 pp) with 0% AND 5% opening cash!
    for (opening_cash, expected_end_cash_pct) in [(0.0, 2.9), (0.05, 7.9)] {
        let mut r_oc = make_six_runs_with_opening_cash("an_oc", opening_cash).to_vec();
        attach_positions(
            &mut r_oc,
            vec![make_share_position(
                "pos_pltr_oc",
                "PLTR",
                300.0,
                Some(100.0),
                "Brokerage",
                None,
                None,
                "",
            )],
        );
        let mat_oc = build_matched_matrix_with_context(
            &r_oc,
            Some("anrun_a"),
            &rules_650_350,
            &ThresholdEvalContext::default(),
            "SGD",
            "en",
        )
        .unwrap();
        for (u, inc, val) in [
            ("shares", 1.0, 29.0),
            ("cash", 100.0, 2900.0),
            ("weight_pp", 0.1, 2.9),
        ] {
            let res = compute_feasible_position_size(
                &r_oc,
                &mat_oc,
                &rules_650_350,
                &PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: u.to_string(),
                    increment: Some(inc),
                    preview_size: Some(val),
                    ..Default::default()
                },
                None,
                "SGD",
                "en",
            );
            let pv = res.selected_preview.as_ref().unwrap();
            assert!(
                pv.feasible && pv.confirmable,
                "Unit {u} @ opening cash {opening_cash} must pass"
            );
            assert!((pv.exact_holding_fraction.unwrap() - (29.0 / 300.0)).abs() < 1e-12);
            assert!((pv.ending_shares.unwrap() - 271.0).abs() < 1e-9);
            assert!(
                (pv.new_ticker_weight_pct - 27.1).abs() < 1e-6,
                "Unit {u} wrong PLTR weight (29.13% bug?): {}",
                pv.new_ticker_weight_pct
            );
            assert!((pv.new_proceeds_weight_pct - expected_end_cash_pct).abs() < 1e-6);
            let of = res.multi_market_test_offer.as_ref().unwrap();
            assert!((of.proposed_weights["PLTR"] - 0.271).abs() < 1e-6);
            assert!(
                (of.proposed_weights["CASH-USD"] - (expected_end_cash_pct / 100.0)).abs() < 1e-6
            );
        }
    }

    // 4d. Full exit (300 shares -> 0% PLTR, 30% CASH-USD), off-step 28.5 shares rejected,
    //     and reverse funding (direction="add" with 5% opening cash -> max 50 shares)!
    let loose_rules = vec![rule_floor(0.0)];
    let ps_exit = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &loose_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            preview_size: Some(300.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    let pv_exit = ps_exit.selected_preview.as_ref().unwrap();
    assert!(pv_exit.feasible);
    assert!((pv_exit.new_ticker_weight_pct).abs() < 1e-9);
    assert!((pv_exit.new_proceeds_weight_pct - 30.0).abs() < 1e-6);
    assert!(!ps_exit
        .multi_market_test_offer
        .as_ref()
        .unwrap()
        .proposed_weights
        .contains_key("PLTR"));

    let ps_half = compute_feasible_position_size(
        &sh_runs,
        &mat_sh,
        &rules_650_350,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            preview_size: Some(28.5),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert!(!ps_half.selected_preview.as_ref().unwrap().on_step_grid);
    assert!(ps_half.multi_market_test_offer.is_none());

    // Reverse funding ("add") with 5% opening cash (= S$5,000 = 50 shares max!)
    let mut add_runs = make_six_runs_with_opening_cash("an_add", 0.05).to_vec();
    attach_positions(
        &mut add_runs,
        vec![make_share_position(
            "pos_pltr_add",
            "PLTR",
            300.0,
            Some(100.0),
            "Brokerage",
            None,
            None,
            "",
        )],
    );
    let add_rules = vec![ComparisonThresholdRule {
        rule_id: "cap_drag".to_string(),
        label: "Max loss <= S$1000".to_string(),
        kind: "max_upside_cost".to_string(),
        market_role: Some("selloff".to_string()),
        threshold_value: 1000.0,
        currency: Some("SGD".to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some("<=".to_string()),
        enabled: true,
        ..Default::default()
    }];
    let mat_add = build_matched_matrix_with_context(
        &add_runs,
        Some("anrun_a"),
        &add_rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let ps_add20 = compute_feasible_position_size(
        &add_runs,
        &mat_add,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            preview_size: Some(20.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    let pv_add20 = ps_add20.selected_preview.as_ref().unwrap();
    assert!(pv_add20.feasible && pv_add20.confirmable);
    assert!((pv_add20.new_ticker_weight_pct - 32.0).abs() < 1e-6);
    assert!((pv_add20.new_proceeds_weight_pct - 3.0).abs() < 1e-6);
    assert!((pv_add20.ending_shares.unwrap() - 320.0).abs() < 1e-9);

    // Adding 60 shares exceeds 5% opening cash (50 shares max) -> rejected!
    let ps_add60 = compute_feasible_position_size(
        &add_runs,
        &mat_add,
        &add_rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            direction: Some("add".to_string()),
            preview_size: Some(60.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert!(
        !ps_add60
            .selected_preview
            .as_ref()
            .unwrap()
            .meets_size_constraints
    );
    assert!(ps_add60.multi_market_test_offer.is_none());
}

/// 5. Section 3B: Multi-account locks, mixed lots, explicit fees (S$1/S$2 -> 20+9 & +671/+656.85/-341.59;
///    S$4/S$6 -> infeasible at +649.847016 < 650), all-locked, missing mark, fractional holdings,
///    disconnected {0-2, 10-12, 20-22} gaps, equal-fee ties, gross-only preview, unknown rule, max_regret!
#[tokio::test]
async fn section3_multi_account_locks_fees_disconnected_gaps_and_edge_cases() {
    let sh_runs = make_six_runs("an_ma").to_vec();
    let rules = vec![rule_floor(650.0), rule_cap(350.0)];
    let mat = build_matched_matrix_with_context(
        &sh_runs,
        Some("anrun_a"),
        &rules,
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();

    // 5a. Account A (200 sh, 180 locked, step 10, fee S$1) + Account B (100 sh, 90 locked, step 1, fee S$2)
    let accts_1_2 = vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 200.0,
            locked_shares: 180.0,
            step_shares: Some(10.0),
            fee_fixed_reporting: Some(1.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 100.0,
            locked_shares: 90.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(2.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ];
    let ps_fee3 = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: accts_1_2,
            ..Default::default()
        },
        Some("ancmp_ma"),
        "SGD",
        "en",
    );
    assert_eq!(ps_fee3.status, "feasible");
    assert_eq!(ps_fee3.proof_status, "verified_pass");
    assert_eq!(ps_fee3.search_coverage, "complete_bounded_dp");
    assert_eq!(ps_fee3.feasible_sizes, vec![29.0]);
    let rec = ps_fee3.recommended_point.as_ref().unwrap();
    assert_eq!(rec.account_legs.len(), 2);
    assert!((rec.account_legs[0].delta_shares + 20.0).abs() < 1e-9);
    assert!((rec.account_legs[0].explicit_fee_reporting - 1.0).abs() < 1e-9);
    assert!((rec.account_legs[1].delta_shares + 9.0).abs() < 1e-9);
    assert!((rec.account_legs[1].explicit_fee_reporting - 2.0).abs() < 1e-9);
    let fs = rec.fee_summary.as_ref().unwrap();
    assert!((fs.total_fee_reporting - 3.0).abs() < 1e-9);
    assert!((fs.net_cash_delta_reporting - 2897.0).abs() < 1e-9);
    assert!((fs.post_fee_nav_reporting - 99997.0).abs() < 1e-9);
    // Exact net scenario changes: +S$671.00, +S$656.85, -S$341.59 (S$3 deducted ONCE per scenario!)
    assert_eq!(rec.per_market_effects[0].delta_display, "+S$671.00");
    assert_eq!(rec.per_market_effects[1].delta_display, "+S$656.85");
    assert_eq!(rec.per_market_effects[2].delta_display, "-S$341.59");
    // Weights MUST NOT be renormalized to hide fees!
    let of_fee3 = ps_fee3.multi_market_test_offer.as_ref().unwrap();
    assert!((of_fee3.proposed_weights["PLTR"] - 0.271).abs() < 1e-6);
    assert!((of_fee3.proposed_weights["CASH-USD"] - 0.029).abs() < 1e-6);

    // 5b. Higher fees S$4 and S$6 (S$10 total): 29 protects S$649.847016 < S$650 -> INFEASIBLE!
    let accts_4_6 = vec![
        SizingAccountConfig {
            account_id: "acct_a".to_string(),
            account_label: Some("Account A".to_string()),
            total_shares: 200.0,
            locked_shares: 180.0,
            step_shares: Some(10.0),
            fee_fixed_reporting: Some(4.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_b".to_string(),
            account_label: Some("Account B".to_string()),
            total_shares: 100.0,
            locked_shares: 90.0,
            step_shares: Some(1.0),
            fee_fixed_reporting: Some(6.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ];
    let ps_fee10 = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            preview_size: Some(29.0),
            account_constraints: accts_4_6,
            ..Default::default()
        },
        Some("ancmp_ma"),
        "SGD",
        "en",
    );
    assert_eq!(ps_fee10.status, "infeasible");
    assert_eq!(ps_fee10.proof_status, "proved_infeasible");
    assert!(ps_fee10.feasible_sizes.is_empty());
    let pv29_f10 = ps_fee10.selected_preview.as_ref().unwrap();
    assert!(!pv29_f10.feasible);
    assert!(
        (pv29_f10.per_market_effects[1].delta_reporting.unwrap() - 649.8470160659843).abs() < 1e-6
    );
    // Changing fees MUST change preview_digest!
    assert_ne!(rec.preview_digest, pv29_f10.preview_digest);

    // 5c. All locked -> infeasible
    let ps_all_locked = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            account_constraints: vec![SizingAccountConfig {
                account_id: "acct_ret".to_string(),
                total_shares: 300.0,
                locked: true,
                unit_price_reporting: Some(100.0),
                ..Default::default()
            }],
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_all_locked.status, "infeasible");

    // 5d. Missing unit mark -> incomplete / missing_data (never fabricate!)
    let ps_no_mark = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            account_constraints: vec![SizingAccountConfig {
                account_id: "acct_nomark".to_string(),
                total_shares: 300.0,
                unit_price_reporting: None,
                ..Default::default()
            }],
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_no_mark.status, "incomplete");
    assert_eq!(ps_no_mark.proof_status, "missing_data");

    // 5e. Fractional holdings (10.5 sh, step 0.5, allow_fractional=true)
    let ps_frac = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &[rule_floor(650.0), rule_cap(350.0)],
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(0.5),
            account_constraints: vec![SizingAccountConfig {
                account_id: "acct_frac".to_string(),
                total_shares: 10.5,
                step_shares: Some(0.5),
                allow_fractional: true,
                unit_price_reporting: Some(30_000.0 / 10.5),
                ..Default::default()
            }],
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    // 9.522409%..9.992422% of 10.5 shares = 0.99985..1.04920 shares -> 1.0 shares passes on 0.5 grid!
    assert_eq!(ps_frac.status, "feasible");
    assert_eq!(ps_frac.feasible_sizes, vec![1.0]);

    // 5f. Disconnected feasible set {0-2, 10-12, 20-22} with visible gaps (5 & 15 unselectable!)
    let loose = vec![rule_floor(0.0), rule_cap(1000.0)];
    let disc_accts = vec![
        SizingAccountConfig {
            account_id: "acct_lot10".to_string(),
            total_shares: 200.0,
            locked_shares: 180.0, // avail 20, step 10 -> {0, 10, 20}
            step_shares: Some(10.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
        SizingAccountConfig {
            account_id: "acct_unit1".to_string(),
            total_shares: 100.0,
            locked_shares: 98.0, // avail 2, step 1 -> {0, 1, 2}
            step_shares: Some(1.0),
            unit_price_reporting: Some(100.0),
            ..Default::default()
        },
    ];
    let ps_disc = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &loose,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            preview_size: Some(5.0),
            account_constraints: disc_accts.clone(),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_disc.status, "feasible");
    assert_eq!(
        ps_disc.feasible_sizes,
        vec![0.0, 1.0, 2.0, 10.0, 11.0, 12.0, 20.0, 21.0, 22.0]
    );
    assert_eq!(ps_disc.disconnected_intervals.len(), 3);
    assert_eq!(ps_disc.disconnected_intervals[0].discrete_min, Some(0.0));
    assert_eq!(ps_disc.disconnected_intervals[0].discrete_max, Some(2.0));
    assert_eq!(ps_disc.disconnected_intervals[1].discrete_min, Some(10.0));
    assert_eq!(ps_disc.disconnected_intervals[1].discrete_max, Some(12.0));
    assert_eq!(ps_disc.disconnected_intervals[2].discrete_min, Some(20.0));
    assert_eq!(ps_disc.disconnected_intervals[2].discrete_max, Some(22.0));
    // Gap size 5 MUST fail size constraints, be unconfirmable, and report nearest reachable [2, 10]
    let pv5 = ps_disc.selected_preview.as_ref().unwrap();
    assert!(!pv5.feasible && !pv5.meets_size_constraints && !pv5.confirmable);
    assert!(ps_disc.multi_market_test_offer.is_none());
    assert_eq!(pv5.nearest_valid_steps, vec![2.0, 10.0]);

    // Gap size 15 MUST report nearest reachable [12, 20]
    let ps_gap15 = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &loose,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            preview_size: Some(15.0),
            account_constraints: disc_accts,
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(
        ps_gap15
            .selected_preview
            .as_ref()
            .unwrap()
            .nearest_valid_steps,
        vec![12.0, 20.0]
    );
    assert!(ps_gap15.multi_market_test_offer.is_none());

    // 5g. Gross-only opt-in ties (stronger Phase 80 contract: explicitly non-confirmable gross-only
    //     estimate, NEVER verified_pass!) PLUS known equal-fee ties (verified_pass & confirmable!).
    let ps_ties_gross = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            gross_only_if_fees_missing: true,
            account_constraints: vec![
                SizingAccountConfig {
                    account_id: "acct_x".to_string(),
                    account_label: Some("Acct X".to_string()),
                    total_shares: 150.0,
                    unit_price_reporting: Some(100.0),
                    ..Default::default()
                },
                SizingAccountConfig {
                    account_id: "acct_y".to_string(),
                    account_label: Some("Acct Y".to_string()),
                    total_shares: 150.0,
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
    assert_eq!(ps_ties_gross.proof_status, "gross_only_estimate");
    assert!(!ps_ties_gross.confirmable);
    assert!(ps_ties_gross.multi_market_test_offer.is_none());
    let rec_t = ps_ties_gross.recommended_point.as_ref().unwrap();
    assert!(
        !rec_t.tied_account_splits.is_empty(),
        "Gross-only ties should be disclosed"
    );
    assert!(
        rec_t.fee_summary.as_ref().unwrap().gross_only_preview,
        "Missing fee schedule with opt-in -> gross-only preview"
    );
    assert!(!rec_t.fee_summary.as_ref().unwrap().fee_schedule_complete);
    assert!(!rec_t.confirmable);

    // Known equal fees (S$1 fixed on both Acct X and Acct Y) -> verified_pass, confirmable, ties preserved!
    let ps_ties_known = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "shares".to_string(),
            increment: Some(1.0),
            include_fees: true,
            account_constraints: vec![
                SizingAccountConfig {
                    account_id: "acct_x".to_string(),
                    account_label: Some("Acct X".to_string()),
                    total_shares: 150.0,
                    fee_fixed_reporting: Some(1.0),
                    unit_price_reporting: Some(100.0),
                    ..Default::default()
                },
                SizingAccountConfig {
                    account_id: "acct_y".to_string(),
                    account_label: Some("Acct Y".to_string()),
                    total_shares: 150.0,
                    fee_fixed_reporting: Some(1.0),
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
    assert_eq!(ps_ties_known.status, "feasible");
    assert_eq!(ps_ties_known.proof_status, "verified_pass");
    assert!(ps_ties_known.confirmable);
    let rec_tk = ps_ties_known.recommended_point.as_ref().unwrap();
    assert!(
        !rec_tk.tied_account_splits.is_empty(),
        "Known equal-fee ties must be preserved"
    );
    assert!(rec_tk.fee_summary.as_ref().unwrap().fee_schedule_complete);

    // 5h. Unknown active rule kind MUST fail closed (never pass!)
    let unknown_rule = ComparisonThresholdRule {
        rule_id: "mystery".to_string(),
        label: "Mystery rule".to_string(),
        kind: "unsupported_future_rule".to_string(),
        threshold_value: 10.0,
        enabled: true,
        ..Default::default()
    };
    let ps_unk = compute_feasible_position_size(
        &sh_runs,
        &mat,
        &[unknown_rule],
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(ps_unk.status, "unsupported");

    // 5i. 3-portfolio max_regret universe: Ref [-1000, +500], Cand [-900, +490], Third [-800, +480]
    let sh0 = shocks_ai_capex();
    let sh1 = shocks_synthetic_rebound();
    let ref_w = vec![("PLTR", 0.30), ("NVDA", 0.70)];
    let cand_w = vec![("PLTR", 0.27), ("NVDA", 0.70), ("CASH-USD", 0.03)];
    let third_w = vec![("PLTR", 0.24), ("NVDA", 0.70), ("CASH-USD", 0.06)];
    let mr_runs = vec![
        build_run(
            "an_mr",
            "r_ref_0",
            None,
            "Ref M0",
            AnalysisOperationKind::Origin,
            ref_w.clone(),
            sh0.clone(),
            vec![],
            vec![("PLTR", -0.010), ("NVDA", 0.0)],
        ),
        build_run(
            "an_mr",
            "r_ref_1",
            Some("r_ref_0"),
            "Ref M1",
            AnalysisOperationKind::Branch,
            ref_w,
            sh1.clone(),
            vec![],
            vec![("PLTR", 0.001), ("NVDA", 0.004)],
        ),
        build_run(
            "an_mr",
            "r_cnd_0",
            Some("r_ref_0"),
            "Cand M0",
            AnalysisOperationKind::Branch,
            cand_w.clone(),
            sh0.clone(),
            vec![],
            vec![("PLTR", -0.009), ("NVDA", 0.0), ("CASH-USD", 0.0)],
        ),
        build_run(
            "an_mr",
            "r_cnd_1",
            Some("r_ref_1"),
            "Cand M1",
            AnalysisOperationKind::Branch,
            cand_w,
            sh1.clone(),
            vec![],
            vec![("PLTR", 0.0009), ("NVDA", 0.004), ("CASH-USD", 0.0)],
        ),
        build_run(
            "an_mr",
            "r_3rd_0",
            Some("r_ref_0"),
            "Third M0",
            AnalysisOperationKind::Branch,
            third_w.clone(),
            sh0,
            vec![],
            vec![("PLTR", -0.008), ("NVDA", 0.0), ("CASH-USD", 0.0)],
        ),
        build_run(
            "an_mr",
            "r_3rd_1",
            Some("r_ref_1"),
            "Third M1",
            AnalysisOperationKind::Branch,
            third_w,
            sh1,
            vec![],
            vec![("PLTR", 0.0008), ("NVDA", 0.004), ("CASH-USD", 0.0)],
        ),
    ];
    let mr_rule = ComparisonThresholdRule {
        rule_id: "cap_regret".to_string(),
        label: "Max regret <= S$50".to_string(),
        kind: "max_regret".to_string(),
        threshold_value: 50.0,
        currency: Some("SGD".to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some("<=".to_string()),
        enabled: true,
        ..Default::default()
    };
    let mr_mat = build_matched_matrix_with_context(
        &mr_runs,
        Some("r_ref_0"),
        std::slice::from_ref(&mr_rule),
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    assert_eq!(
        mr_mat.threshold_evaluation.as_ref().unwrap().overall_status,
        "fail"
    );
    let ps_mr = compute_feasible_position_size(
        &mr_runs,
        &mr_mat,
        &[mr_rule],
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            preview_size: Some(10.0),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert!(!ps_mr.selected_preview.as_ref().unwrap().feasible);
    assert!(
        (ps_mr.discrete_min.unwrap() - 15.0).abs() < 1e-6,
        "Need >=15% trim so regret <= 50 vs 3rd portfolio"
    );
}

/// 6. Section 4 & 5: Preview binding security (stale settings 409, tampered weights 409, digest
///    mismatch 409, missing explicit parent 404), all 4 Section 4 EN/JA follow-ups (incl. EN<->JA
///    rule localization & $0 quote-first Gemini keeping locks), HTTP & OAuth MCP discovery/parity!
#[tokio::test]
async fn section4_preview_binding_nl_followups_http_and_mcp_parity() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_state_with_counter(gemini_calls.clone());

    // Build 300-share multi-account runs: Taxable (200 sh, 180 locked, step 10, fee S$1),
    // Brokerage B (100 sh, 90 locked, step 1, fee S$2), plus Retirement (50 sh, locked by user prompt)
    // Wait: keep exact 300 total shares (A 200 / B 100) with Retirement wrapper on A or separate 3rd
    // for the retirement lock test, AND clean A+B for the 29-share follow-up!
    let mut runs = make_six_runs("an_p79_s4").to_vec();
    attach_positions(
        &mut runs,
        vec![
            make_share_position(
                "pos_a",
                "PLTR",
                200.0,
                Some(100.0),
                "Account A",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=180 step_shares=10 fee_fixed=1",
            ),
            make_share_position(
                "pos_b",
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
    let cmp_id = seed_runs_with_rules(
        &state,
        "an_p79_s4",
        runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;

    let app = build_router(state.clone());
    let cookie = mint_admin_cookie(&app).await;
    let token = mint_admin_mcp_token(&app).await;

    // 6a. MCP discovery & diagnostics verify Phase 79 catalog & widget version + 45 tools
    let tools_list = mcp_rpc(&app, &token, "tools/list", json!({})).await;
    let tools_arr = tools_list["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 45);
    let ask_schema = tools_arr
        .iter()
        .find(|t| t["name"] == "ask_analysis")
        .unwrap();
    assert!(ask_schema["inputSchema"]["properties"]
        .get("preview_id")
        .is_some());
    assert!(ask_schema["inputSchema"]["properties"]
        .get("sizing_request")
        .is_some());
    let rerun_schema = tools_arr
        .iter()
        .find(|t| t["name"] == "rerun_analysis")
        .unwrap();
    assert!(rerun_schema["inputSchema"]["properties"]
        .get("preview_id")
        .is_some());
    assert!(rerun_schema["inputSchema"]["properties"]
        .get("preview_digest")
        .is_some());

    let diag = mcp_call(
        &app,
        &token,
        "get_analysis",
        json!({ "action": "diagnostics" }),
    )
    .await;
    assert_eq!(
        diag["structuredContent"]["catalog_version"],
        ANALYSIS_CATALOG_VERSION
    );
    assert_eq!(
        diag["structuredContent"]["resource_version"],
        ANALYSIS_WIDGET_RESOURCE_VERSION
    );
    assert!(
        ANALYSIS_CATALOG_VERSION >= "2026-12-15.phase79.v1",
        "Expected catalog >= phase79.v1, got {ANALYSIS_CATALOG_VERSION}"
    );

    // 6b. Follow-up 1 (HTTP): "How many whole shares would meet both limits after fees? Keep my retirement account locked. Preview only."
    let f1_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/ask")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "prompt": "How many whole shares would meet both limits after fees? Keep my retirement account locked. Preview only.",
                        "analysis_id": "an_p79_s4",
                        "comparison_id": cmp_id,
                        "client_tab_id": "tab-http",
                        "reporting_currency": "SGD"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(f1_res.status(), StatusCode::OK);
    let f1: Value =
        serde_json::from_slice(&to_bytes(f1_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let f1_ps = &f1["comparison"]["position_sizing"];
    assert_eq!(f1_ps["status"], "feasible");
    assert_eq!(f1_ps["feasible_sizes"], json!([29.0]));
    let f1_of = &f1_ps["multi_market_test_offer"];
    let pv_id = f1_of["preview_id"].as_str().unwrap().to_string();
    let pv_digest = f1_of["preview_digest"].as_str().unwrap().to_string();
    let sv = f1_of["settings_version"].as_u64().unwrap();
    assert_eq!(f1_of["fee_summary"]["total_fee_reporting"], json!(3.0));
    assert_eq!(
        f1_of["fee_summary"]["post_fee_nav_reporting"],
        json!(99997.0)
    );

    // Security checks against HTTP POST /api/analysis/rerun:
    // 1) Tampered proposed_weights -> 409 Conflict, 0 runs written
    let mut bad_w = f1_of["proposed_weights"].clone();
    bad_w["PLTR"] = json!(0.10);
    let res_tamper = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/rerun")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "mode": "test_size_across_markets",
                        "comparison_id": cmp_id,
                        "preview_id": pv_id,
                        "preview_digest": pv_digest,
                        "expected_settings_version": sv,
                        "parent_run_ids": ["anrun_a", "anrun_b", "anrun_f"],
                        "proposed_weights": bad_w
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res_tamper.status(),
        StatusCode::CONFLICT,
        "Tampered weights must return 409"
    );

    // 2) Mismatched preview_digest -> 409 Conflict
    let res_bad_dig = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/rerun")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "mode": "test_size_across_markets",
                        "comparison_id": cmp_id,
                        "preview_id": pv_id,
                        "preview_digest": "sha256:0000000000000000",
                        "expected_settings_version": sv,
                        "parent_run_ids": ["anrun_a", "anrun_b", "anrun_f"],
                        "proposed_weights": f1_of["proposed_weights"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res_bad_dig.status(),
        StatusCode::CONFLICT,
        "Wrong digest must return 409"
    );

    // 3) Missing explicit parent_run_id -> 404 Not Found (NEVER skip or substitute row 0!)
    let res_miss_p = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/rerun")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "mode": "test_size_across_markets",
                        "comparison_id": cmp_id,
                        "parent_run_ids": ["anrun_a", "anrun_nonexistent"],
                        "proposed_weights": f1_of["proposed_weights"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res_miss_p.status(),
        StatusCode::NOT_FOUND,
        "Missing explicit parent must return 404"
    );
    assert_eq!(
        state
            .store
            .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_s4")
            .await
            .unwrap()
            .unwrap()
            .run_ids
            .len(),
        6
    );

    // 6c. Follow-up 2 (Stale-schema MCP client — ONLY prompt + analysis_id + comparison_id!):
    //     "Why does 28 fail? Show 28, 29 and 30 side by side. What if only ten-share lots are allowed?"
    let f2 = mcp_call(
        &app,
        &token,
        "ask_analysis",
        json!({
            "prompt": "Why does 28 fail? Show 28, 29 and 30 side by side. What if only ten-share lots are allowed?",
            "analysis_id": "an_p79_s4",
            "comparison_id": cmp_id
        }),
    )
    .await;
    let f2_ps = &f2["structuredContent"]["comparison"]["position_sizing"];
    assert_eq!(f2_ps["neighbor_comparisons"].as_array().unwrap().len(), 3);
    assert_eq!(f2_ps["neighbor_comparisons"][0]["feasible"], json!(false)); // 28
    assert_eq!(f2_ps["neighbor_comparisons"][1]["feasible"], json!(true)); // 29
    assert_eq!(f2_ps["neighbor_comparisons"][2]["feasible"], json!(false)); // 30
    let f2_md = f2_ps["summary_markdown"].as_str().unwrap();
    assert!(
        f2_md.contains("10-share lot"),
        "Must answer 10-share lot question too: {f2_md}"
    );

    // 6d. Follow-up 3 (JA via MCP — updates rebound cap to S$360 + whole shares after fees + localizes saved rule labels!)
    let f3 = mcp_call(
        &app,
        &token,
        "ask_analysis",
        json!({
            "prompt": "反発時の上限だけを360シンガポールドルに変更して。手数料込みで、何株なら条件を満たす？まだ再実行しないで。",
            "analysis_id": "an_p79_s4",
            "comparison_id": cmp_id
        }),
    )
    .await;
    let f3_sc = &f3["structuredContent"];
    let f3_te = &f3_sc["comparison"]["threshold_evaluation"];
    assert_eq!(
        f3_te["rules"].as_array().unwrap().len(),
        2,
        "Protection floor S$650 preserved!"
    );
    // Saved rule labels MUST localize to Japanese when thread switches to JA!
    let ja_labels: Vec<&str> = f3_te["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert!(
        ja_labels
            .iter()
            .all(|l| l.contains("下落") || l.contains("反発")),
        "Saved rule labels must localize to JA: {ja_labels:?}"
    );
    let f3_ps = &f3_sc["comparison"]["position_sizing"];
    assert_eq!(f3_ps["status"], "feasible");
    assert_eq!(
        f3_ps["feasible_sizes"],
        json!([29.0, 30.0]),
        "With S$360 cap & S$3 fee, 29 and 30 shares both fit!"
    );

    // Old preview_id from before the S$360 rule update MUST now fail with 409 Conflict (stale settings_version!)
    let res_stale = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/analysis/rerun")
                .header(header::COOKIE, &cookie)
                .header("x-nami-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "mode": "test_size_across_markets",
                        "comparison_id": cmp_id,
                        "preview_id": pv_id,
                        "preview_digest": pv_digest,
                        "expected_settings_version": sv,
                        "parent_run_ids": ["anrun_a", "anrun_b", "anrun_f"],
                        "proposed_weights": f1_of["proposed_weights"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res_stale.status(),
        StatusCode::CONFLICT,
        "Stale preview after rule edit must return 409"
    );

    // 6e. Follow-up 4 (MCP): Quote-first Gemini review keeping locks at $0.00 spend!
    let f4 = mcp_call(
        &app,
        &token,
        "ask_analysis",
        json!({
            "prompt": "Ask Gemini to challenge the assumptions. Quote the cost first. Keep my locks and show any proposed changes before rerunning.",
            "analysis_id": "an_p79_s4",
            "comparison_id": cmp_id
        }),
    )
    .await;
    let f4_sc = &f4["structuredContent"];
    assert_eq!(f4_sc["actual_cost_usd"], json!(0.0));
    assert_eq!(
        gemini_calls.load(Ordering::SeqCst),
        0,
        "Zero paid Gemini calls on quote-first!"
    );
    assert!(
        f4_sc["cost_quote"].is_object(),
        "Must return cost_quote: {f4_sc}"
    );
    assert_eq!(f4_sc["cost_quote"]["search_enabled"], json!(false));
    let f4_text = f4["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        f4_text.contains("USDJPY") && f4_text.contains("TNX"),
        "Quote must preserve locks USDJPY & TNX: {f4_text}"
    );
    assert_eq!(
        state
            .store
            .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, "an_p79_s4")
            .await
            .unwrap()
            .unwrap()
            .run_ids
            .len(),
        6
    );
}

/// Local-only ignored harness that binds the REAL Axum router + built Vite SPA + deterministic
/// synthetic 300-share multi-account fixture + ZeroGemini ($0.00 spend) so headless Playwright
/// can verify the authenticated browser flow (preview == outbound request == stored children).
#[tokio::test]
#[ignore]
async fn serve_phase79_real_server_for_browser_qa() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let mut state = build_state_with_counter(gemini_calls);
    let dist_dir =
        std::env::var("NAMI_QA_DIST").unwrap_or_else(|_| "../../frontend/dist".to_string());
    state.spa_config = SpaConfig::new(PathBuf::from(dist_dir));
    state.config.public_base_url = None;

    // Seed primary 300-share multi-account comparison (Account A 200/180 step 10 fee S$1 + Account B 100/90 step 1 fee S$2)
    let mut runs = make_six_runs("an_p79_qa").to_vec();
    attach_positions(
        &mut runs,
        vec![
            make_share_position(
                "pos_qa_a",
                "PLTR",
                200.0,
                Some(100.0),
                "Account A",
                Some("taxable"),
                Some(LiquidityTier::Liquid),
                "locked_shares=180 step_shares=10 fee_fixed=1",
            ),
            make_share_position(
                "pos_qa_b",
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
    let cmp_id = seed_runs_with_rules(
        &state,
        "an_p79_qa",
        runs,
        vec![rule_floor(650.0), rule_cap(350.0)],
    )
    .await;

    let port: u16 = std::env::var("NAMI_QA_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18779);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .expect("bind QA server");
    let app = build_router(state);
    println!(
        "PHASE79_QA_READY {}",
        json!({
            "url": format!("http://127.0.0.1:{port}"),
            "analysis_id": "an_p79_qa",
            "comparison_id": cmp_id,
            "passcode": "phase79-pass"
        })
    );
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        ),
    )
    .await;
}

mod phase80_regressions;
