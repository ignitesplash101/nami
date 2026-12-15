//! Phase 78: Persistent Comparison Limits, False-Pass Prevention, Borderline Sub-Cent Precision,
//! Deterministic Feasible Position Sizing (10,001-point brute-force cross-check + 720 permutations),
//! Preview-then-Run Multi-Market Child Execution, and Cross-Client Web/HTTP/MCP Parity.
//!
//! Uses the exact Phase 78 synthetic fixture (kept strictly separate from legacy Phase 77 vintage):
//!   SGD 100,000 · 4W AI Capex Unwind · pricing & FX close 2026-12-11 · weekly factor bar 2026-12-07
//!   Completion disabled.
//!   Full book:    PLTR 30%, NVDA 30%, MSFT 25%, VTI 15%
//!   Trimmed book: PLTR 27%, NVDA 30%, MSFT 25%, VTI 15%, CASH-USD 3%
//!
//!   Exact signed effects for the 10% PLTR trim (Alt − Full):
//!     AI Capex Unwind  (A, C): +697.2375258118664 SGD (+0.697238 pp)
//!     Rates & FX edit  (B, D): +682.6003614475703 SGD (+0.682600 pp)
//!     Synthetic rebound(F, G): -350.2654364281443 SGD (-0.350265 pp)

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
    AnalysisKind, AnalysisOperationKind, AnalysisRunRecord, AnalysisThreadRecord,
    ComparisonThresholdRule, PositionSizingRequest, ThresholdRuleMutation,
    ANALYSIS_CATALOG_VERSION, ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::config::Config;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::analysis_compare::{compute_comparison_set, CompareRequestOptions};
use nami_server::analysis_matrix::{build_matched_matrix_with_context, ThresholdEvalContext};
use nami_server::analysis_service::{
    ask_analysis, resolve_comparison_view, AskAnalysisInput, ResolveComparisonInput,
    DEFAULT_ANALYSIS_OWNER,
};
use nami_server::analysis_sizing::compute_feasible_position_size;
use nami_server::build_router;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const EFF_ORIG_SGD: f64 = 697.2375258118664;
const EFF_EDIT_SGD: f64 = 682.6003614475703;
const EFF_REBOUND_SGD: f64 = -350.2654364281443;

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

fn full_weights() -> Vec<(&'static str, f64)> {
    vec![
        ("PLTR", 0.30),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", 0.15),
    ]
}

fn trim_weights() -> Vec<(&'static str, f64)> {
    vec![
        ("PLTR", 0.27),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", 0.15),
        ("CASH-USD", 0.03),
    ]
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
    factor_date: &str,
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
        effective_factor_date: Some(factor_date.to_string()),
        effective_factor_observation_end: Some(factor_date.to_string()),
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
        input_pin_hash: format!("pin_p78_{id}"),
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

/// Exact Phase 78 six-case synthetic fixture:
///   C − A = +697.2375258118664 SGD
///   D − B = +682.6003614475703 SGD
///   G − F = -350.2654364281443 SGD
fn make_phase78_six_runs(analysis_id: &str) -> [AnalysisRunRecord; 6] {
    let pltr_full_a = -10.0 * EFF_ORIG_SGD / 100_000.0;
    let pltr_trim_c = 0.9 * pltr_full_a;
    let pltr_full_b = -10.0 * EFF_EDIT_SGD / 100_000.0;
    let pltr_trim_d = 0.9 * pltr_full_b;
    let pltr_full_f = -10.0 * EFF_REBOUND_SGD / 100_000.0;
    let pltr_trim_g = 0.9 * pltr_full_f;

    let run_a = build_run(
        analysis_id,
        "anrun_a",
        None,
        "AI capex unwind",
        AnalysisOperationKind::Origin,
        full_weights(),
        shocks_ai_capex(),
        vec![],
        vec![
            ("PLTR", pltr_full_a),
            ("NVDA", -0.0640),
            ("MSFT", -0.0320),
            ("VTI", -0.0164),
        ],
        "2026-12-07",
    );
    let run_b = build_run(
        analysis_id,
        "anrun_b",
        Some("anrun_a"),
        "Rates and FX edit",
        AnalysisOperationKind::Branch,
        full_weights(),
        shocks_rates_fx_edit(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", pltr_full_b),
            ("NVDA", -0.0672),
            ("MSFT", -0.0294),
            ("VTI", -0.0165),
        ],
        "2026-12-07",
    );
    let run_c = build_run(
        analysis_id,
        "anrun_c",
        Some("anrun_a"),
        "AI capex unwind · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_ai_capex(),
        vec![],
        vec![
            ("PLTR", pltr_trim_c),
            ("NVDA", -0.0640),
            ("MSFT", -0.0320),
            ("VTI", -0.0164),
            ("CASH-USD", 0.0),
        ],
        "2026-12-07",
    );
    let run_d = build_run(
        analysis_id,
        "anrun_d",
        Some("anrun_b"),
        "Rates and FX edit · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_rates_fx_edit(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", pltr_trim_d),
            ("NVDA", -0.0672),
            ("MSFT", -0.0294),
            ("VTI", -0.0165),
            ("CASH-USD", 0.0),
        ],
        "2026-12-07",
    );
    let run_f = build_run(
        analysis_id,
        "anrun_f",
        Some("anrun_a"),
        "Synthetic rebound",
        AnalysisOperationKind::Branch,
        full_weights(),
        shocks_synthetic_rebound(),
        vec![],
        vec![
            ("PLTR", pltr_full_f),
            ("NVDA", 0.0302),
            ("MSFT", 0.0170),
            ("VTI", 0.0090),
        ],
        "2026-12-07",
    );
    let run_g = build_run(
        analysis_id,
        "anrun_g",
        Some("anrun_f"),
        "Synthetic rebound · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_synthetic_rebound(),
        vec![],
        vec![
            ("PLTR", pltr_trim_g),
            ("NVDA", 0.0302),
            ("MSFT", 0.0170),
            ("VTI", 0.0090),
            ("CASH-USD", 0.0),
        ],
        "2026-12-07",
    );
    [run_a, run_b, run_c, run_d, run_f, run_g]
}

/// Separate archived Phase 77 borderline vintage (Dec 14 factor label, rebound cost S$349.5609425)
/// kept strictly isolated from the Phase 78 fixture.
fn make_archived_borderline_six_runs(analysis_id: &str) -> [AnalysisRunRecord; 6] {
    let mut runs = make_phase78_six_runs(analysis_id);
    let pltr_full_f = 10.0 * 349.5609425 / 100_000.0;
    let pltr_trim_g = 0.9 * pltr_full_f;
    for r in &mut runs {
        r.effective_factor_date = Some("2026-12-14".to_string());
    }
    runs[4].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] = json!(pltr_full_f);
    runs[4].payload["portfolio_pnl"]["total_pnl"] = json!(pltr_full_f + 0.0302 + 0.0170 + 0.0090);
    runs[5].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] = json!(pltr_trim_g);
    runs[5].payload["portfolio_pnl"]["total_pnl"] = json!(pltr_trim_g + 0.0302 + 0.0170 + 0.0090);
    runs
}

struct Phase78Market;

impl Phase78Market {
    fn base_price(tk: &str) -> f64 {
        match tk {
            "PLTR" => 72.50,
            "NVDA" => 138.20,
            "MSFT" => 442.10,
            "VTI" => 295.40,
            "SPY" => 604.0,
            "ACWI" => 121.0,
            "XLK" => 240.0,
            "XLC" => 96.0,
            "MTUM" => 210.0,
            "^TNX" => 4.35,
            "^VIX" => 14.5,
            "USDJPY=X" => 161.5599976,
            "USDSGD=X" => 1.29760003,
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
        let mkt = (Self::splitmix(787_u64.wrapping_add((step as u64) * 131)) - 0.5) * 0.04;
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
impl MarketDataProvider for Phase78Market {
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

struct CountingZeroCallGemini {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl GeminiTransport for CountingZeroCallGemini {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> nami_core::errors::Result<GenerateContentResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

fn build_phase78_state(gemini_calls: Arc<AtomicUsize>) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 5.0,
        daily_llm_run_cap: 20,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };
    let market: Arc<dyn MarketDataProvider> = Arc::new(Phase78Market);
    let store = Arc::new(InMemoryFirestoreStore::new());
    let deps = Arc::new(ScenarioEngineDeps {
        config: cfg.clone(),
        market,
        warm_cache: Arc::new(WarmCache::with_stores(None, None)),
        scenario_cache: Arc::new(InMemoryCache::new()),
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });
    let transport: Arc<dyn GeminiTransport> = Arc::new(CountingZeroCallGemini {
        calls: gemini_calls,
    });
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
        passcode_override: Some("phase78-admin-pass".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("nonexistent-spa-dir")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
}

async fn seed_phase78_comparison(
    state: &AppState,
    analysis_id: &str,
) -> (AnalysisThreadRecord, String, Vec<AnalysisRunRecord>) {
    let runs = make_phase78_six_runs(analysis_id).to_vec();
    let now = Utc::now();
    let thread = AnalysisThreadRecord {
        analysis_id: analysis_id.to_string(),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        title: "Phase 78 Synthetic Comparison".to_string(),
        language: "en".to_string(),
        active_run_id: "anrun_a".to_string(),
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
        .expect("save thread");
    for r in &runs {
        state.store.save_analysis_run(r).await.expect("save run");
    }
    let cmp = resolve_comparison_view(
        state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: None,
            analysis_id: Some(analysis_id.to_string()),
            run_ids: runs.iter().map(|r| r.run_id.clone()).collect(),
            baseline_run_id: Some("anrun_a".to_string()),
            target_run_id: Some("anrun_c".to_string()),
            reference_run_id: Some("anrun_a".to_string()),
            reporting_currency: Some("SGD".to_string()),
            comparison_mode: Some("matrix".to_string()),
            language: Some("en".to_string()),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .expect("initial 6-case comparison");
    let reloaded = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, analysis_id)
        .await
        .unwrap()
        .unwrap();
    (
        reloaded,
        cmp.comparison_id.expect("persisted comparison_id"),
        runs,
    )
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
                    json!({ "passcode": "phase78-admin-pass" }).to_string(),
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
                        "client_name": "Phase 78 Test MCP Client",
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

    let verifier = "phase78-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun+scenario%3Arun&state=st78&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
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
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun+scenario%3Arun&state=st78&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase78-admin-pass&decision=approve"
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
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": method,
                        "params": params
                    })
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

fn rule_floor(val: f64, ccy: &str) -> ComparisonThresholdRule {
    ComparisonThresholdRule {
        rule_id: "selloff_protection".to_string(),
        label: format!("Save >= {ccy} {val:.0} in sell-offs"),
        kind: "min_savings".to_string(),
        market_role: Some("selloff".to_string()),
        threshold_value: val,
        currency: Some(ccy.to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some(">=".to_string()),
        enabled: true,
        ..Default::default()
    }
}

fn rule_cap(val: f64, ccy: &str) -> ComparisonThresholdRule {
    ComparisonThresholdRule {
        rule_id: "rebound_upside_cap".to_string(),
        label: format!("Give up <= {ccy} {val:.0} in rebound"),
        kind: "max_upside_cost".to_string(),
        market_role: Some("rebound".to_string()),
        threshold_value: val,
        currency: Some(ccy.to_string()),
        unit: "reporting_money".to_string(),
        comparator: Some("<=".to_string()),
        enabled: true,
        ..Default::default()
    }
}

/// 1. P0 False-Pass Reproduction & Fix across Service, HTTP, and OAuth MCP (EN + JA).
#[tokio::test]
async fn section1_three_turn_false_pass_reproduction_en_ja_service_http_mcp() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase78_state(gemini_calls.clone());
    let (th, cmp_id, _) = seed_phase78_comparison(&state, "an_p78_s1").await;
    let app = build_router(state.clone());
    let cookie = mint_admin_cookie(&app).await;
    let token = mint_admin_mcp_token(&app).await;

    let turn1_prompt = "Using these six cases only, does cutting PLTR by 10% of the position save at least S$690 in each sell-off while giving up at most S$300 in the rebound? Show the math. No new runs.";
    let turn2_prompt_en = "Raise only the rebound cap to S$360. Keep the protection floor and the six cases unchanged. Do I pass now?";
    let turn3_prompt = "Using these six cases only, does cutting PLTR by 10% of the position save at least S$690 in each sell-off while giving up at most S$360 in the rebound? Show the math. No new runs.";

    // --- TURN 1 via HTTP POST /api/analysis/ask ---
    let t1_res = app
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
                        "prompt": turn1_prompt,
                        "analysis_id": th.analysis_id,
                        "comparison_id": cmp_id,
                        "reporting_currency": "SGD"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(t1_res.status(), StatusCode::OK);
    let t1: Value =
        serde_json::from_slice(&to_bytes(t1_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let t1_te = &t1["comparison"]["threshold_evaluation"];
    assert_eq!(t1_te["overall_status"], "fail", "Turn 1 must fail");
    assert_eq!(
        t1_te["failed_checks_count"], 2,
        "Turn 1 must identify BOTH failures (edited sell-off + rebound cap): {t1_te}"
    );
    assert_eq!(t1_te["passed_checks_count"], 1);
    assert_eq!(t1_te["checks"].as_array().unwrap().len(), 3);
    assert_eq!(t1_te["rules"].as_array().unwrap().len(), 2);
    let t1_hl = t1_te["headline"].as_str().unwrap();
    assert!(t1_hl.starts_with("No."), "Turn 1 headline: {t1_hl}");
    assert!(
        t1_hl.contains("682.60") && t1_hl.contains("350.27"),
        "Turn 1 headline must cite both failures: {t1_hl}"
    );
    assert_eq!(t1["comparison"]["runs"].as_array().unwrap().len(), 6);

    // --- TURN 2 (EN) via OAuth MCP ask_analysis (same comparison_id & 6 runs!) ---
    let t2_mcp = mcp_call(
        &app,
        &token,
        "ask_analysis",
        json!({
            "prompt": turn2_prompt_en,
            "analysis_id": th.analysis_id,
            "comparison_id": cmp_id,
            "reporting_currency": "SGD"
        }),
    )
    .await;
    let t2_sc = &t2_mcp["structuredContent"];
    let t2_te = &t2_sc["comparison"]["threshold_evaluation"];
    assert_eq!(
        t2_te["overall_status"], "fail",
        "P0 FALSE PASS REGRESSION: Turn 2 MUST be 'fail', never 'pass'! got: {t2_te}"
    );
    assert_eq!(
        t2_te["rules"].as_array().unwrap().len(),
        2,
        "Protection floor must be preserved"
    );
    assert_eq!(
        t2_te["checks"].as_array().unwrap().len(),
        3,
        "All 3 market checks must run"
    );
    assert_eq!(t2_te["passed_checks_count"], 2);
    assert_eq!(t2_te["failed_checks_count"], 1);
    assert_eq!(t2_te["can_undo"], true);
    let t2_hl = t2_te["headline"].as_str().unwrap();
    assert!(
        t2_hl.starts_with("No."),
        "Turn 2 must lead with No.: {t2_hl}"
    );
    assert!(
        t2_hl.contains("682.60") && t2_hl.contains("7.40") && t2_hl.contains("360"),
        "Turn 2 must lead with binding failure (S$682.60 vs S$690, short S$7.40) and highlight S$300 -> S$360: {t2_hl}"
    );
    // Verify exact 3 check margins: +S$7.24, -S$7.40, +S$9.73
    let checks = t2_te["checks"].as_array().unwrap();
    let orig_chk = checks
        .iter()
        .find(|c| c["baseline_run_id"] == "anrun_a")
        .expect("orig selloff check (anrun_a)");
    let edit_chk = checks
        .iter()
        .find(|c| c["baseline_run_id"] == "anrun_b")
        .expect("edit selloff check (anrun_b)");
    let reb_chk = checks
        .iter()
        .find(|c| c["kind"] == "max_upside_cost")
        .expect("rebound cap check");
    assert_eq!(orig_chk["status"], "pass");
    assert!((orig_chk["margin"].as_f64().unwrap() - (EFF_ORIG_SGD - 690.0)).abs() < 1e-6);
    assert_eq!(edit_chk["status"], "fail");
    assert!((edit_chk["margin"].as_f64().unwrap() - (EFF_EDIT_SGD - 690.0)).abs() < 1e-6);
    assert_eq!(reb_chk["status"], "pass");
    assert!((reb_chk["margin"].as_f64().unwrap() - (360.0 - EFF_REBOUND_SGD.abs())).abs() < 1e-6);
    // Highlight exactly one change: S$300 -> S$360
    let changes = t2_te["limit_changes"].as_array().unwrap();
    let updated: Vec<&Value> = changes
        .iter()
        .filter(|c| c["action"] == "updated")
        .collect();
    assert_eq!(updated.len(), 1, "Exactly one limit changed: {changes:?}");
    assert!(
        updated[0]["before_display"]
            .as_str()
            .unwrap()
            .contains("300")
            && updated[0]["after_display"]
                .as_str()
                .unwrap()
                .contains("360"),
        "Change summary must highlight 300 -> 360: {:?}",
        updated[0]
    );
    assert_eq!(
        t2_sc["comparison"]["ordered_run_ids"]
            .as_array()
            .unwrap()
            .len(),
        6
    );

    // --- TURN 3 via service ask_analysis (repeat explicit S$690 / S$360) ---
    let t3 = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: turn3_prompt.to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("turn 3");
    let t3_te = t3
        .comparison
        .as_ref()
        .and_then(|c| c.threshold_evaluation.as_ref())
        .expect("turn 3 threshold_evaluation");
    assert_eq!(t3_te.overall_status, "fail");
    assert_eq!(t3_te.failed_checks_count, 1);
    assert_eq!(t3_te.passed_checks_count, 2);

    // --- TURN 2 (JA) on a fresh isolated state: verify exact Japanese single-limit update ---
    let state_ja = build_phase78_state(gemini_calls.clone());
    let (th_ja, cmp_ja, _) = seed_phase78_comparison(&state_ja, "an_p78_s1_ja").await;
    let _ = ask_analysis(
        &state_ja,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: turn1_prompt.to_string(),
            analysis_id: Some(th_ja.analysis_id.clone()),
            comparison_id: Some(cmp_ja.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("ja turn 1 seed");
    let ja_t2 = ask_analysis(
        &state_ja,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "反発時の上限だけを360シンガポールドルに変更して。下落時の条件はそのままで、全部の条件を満たす？".to_string(),
            analysis_id: Some(th_ja.analysis_id.clone()),
            comparison_id: Some(cmp_ja.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("ja turn 2");
    let ja_te = ja_t2
        .comparison
        .as_ref()
        .and_then(|c| c.threshold_evaluation.as_ref())
        .expect("ja threshold_evaluation");
    assert_eq!(ja_te.overall_status, "fail", "JA turn 2 must fail");
    assert_eq!(ja_te.rules.len(), 2, "JA turn 2 must keep both rules");
    assert_eq!(ja_te.checks.len(), 3, "JA turn 2 must check all 3 markets");
    assert!(
        ja_te.headline.starts_with("いいえ") && ja_te.headline.contains("682.60"),
        "JA headline must lead with いいえ and binding failure: {}",
        ja_te.headline
    );

    // Zero new runs created across both threads, 0 Gemini calls
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&th.analysis_id))
            .await
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        state_ja
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&th_ja.analysis_id))
            .await
            .unwrap()
            .len(),
        6
    );
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// 2. Persistence Tour, Undo, Stale-Tab 409 Conflict, Zero Allowance, Ambiguity Clarification,
/// Preview Deep Links, Missing Rebound Known-Failure Distinction, and Archived Sub-Cent Borderline.
#[tokio::test]
async fn section2_limit_persistence_tour_conflicts_undo_preview_zero_and_borderline() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase78_state(gemini_calls.clone());
    let (th, cmp_id, _) = seed_phase78_comparison(&state, "an_p78_s2").await;

    // Seed S$690 floor & S$360 cap as saved settings (version 2)
    let saved = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "replace_all".to_string(),
                rules: vec![rule_floor(690.0, "SGD"), rule_cap(360.0, "SGD")],
                rule_id: None,
                expected_settings_version: Some(1),
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .expect("save v2");
    assert_eq!(
        saved
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .settings_version,
        2
    );
    assert_eq!(
        saved.threshold_evaluation.as_ref().unwrap().overall_status,
        "fail"
    );

    // --- Persistence Tour: reopen -> JPY & JA -> explain rebound -> back to all markets -> return to SGD ---
    let jpy_ja = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            reporting_currency: Some("JPY".to_string()),
            language: Some("ja".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("reopen JPY+JA");
    let jpy_te = jpy_ja.threshold_evaluation.as_ref().unwrap();
    assert_eq!(jpy_te.rules.len(), 2);
    assert_eq!(jpy_te.checks.len(), 3);
    assert_eq!(
        jpy_te.overall_status, "fail",
        "Display FX switch must preserve economic verdict"
    );
    assert_eq!(jpy_ja.ordered_run_ids.len(), 6);
    assert_eq!(jpy_te.rules[0].currency.as_deref(), Some("SGD"));
    assert!((jpy_te.rules[0].threshold_value - 690.0).abs() < 1e-9);

    // Pair focus on rebound (F -> G) with persist: false
    let reb_focus = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            baseline_run_id: Some("anrun_f".to_string()),
            target_run_id: Some("anrun_g".to_string()),
            reporting_currency: Some("JPY".to_string()),
            language: Some("ja".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("rebound focus");
    assert_eq!(
        reb_focus.ordered_run_ids.len(),
        6,
        "Rebound focus must preserve 6 members"
    );
    assert_eq!(
        reb_focus.threshold_evaluation.as_ref().unwrap().rules.len(),
        2
    );

    // Return to all markets in SGD EN
    let back_sgd = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            language: Some("en".to_string()),
            comparison_mode: Some("matrix".to_string()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("return SGD");
    let back_te = back_sgd.threshold_evaluation.as_ref().unwrap();
    assert_eq!(back_te.rules.len(), 2);
    assert_eq!(back_te.checks.len(), 3);
    assert_eq!(back_te.overall_status, "fail");
    assert_eq!(back_sgd.ordered_run_ids.len(), 6);
    assert_eq!(back_sgd.reference_run_id.as_deref(), Some("anrun_a"));
    assert!((back_te.rules[0].threshold_value - 690.0).abs() < 1e-9);
    assert!((back_te.rules[1].threshold_value - 360.0).abs() < 1e-9);

    // --- Stale-Tab Conflict (expected_settings_version = 1 while saved is 2) ---
    let conflict = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "update".to_string(),
                rules: vec![rule_floor(680.0, "SGD")],
                rule_id: None,
                expected_settings_version: Some(1),
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await;
    assert!(
        conflict.is_err(),
        "Stale settings version must fail with Conflict"
    );

    // --- Floor-Only Update (S$690 -> S$680, cap S$360 preserved) -> NOW PASSES! ---
    let floor_upd = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "update".to_string(),
                rules: vec![rule_floor(680.0, "SGD")],
                rule_id: None,
                expected_settings_version: Some(2),
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .expect("floor update");
    let fl_te = floor_upd.threshold_evaluation.as_ref().unwrap();
    assert_eq!(fl_te.overall_status, "pass");
    assert_eq!(fl_te.rules.len(), 2);
    assert_eq!(fl_te.settings_version, 3);

    // --- Preview (is_preview: true) leaves saved v3 untouched & emits preview deep link ---
    let prev = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "update".to_string(),
                rules: vec![rule_cap(0.0, "SGD")], // Zero upside allowance MUST be accepted!
                rule_id: None,
                expected_settings_version: None,
                is_preview: true,
            }),
            is_preview: true,
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("zero allowance preview");
    let pv_te = prev.threshold_evaluation.as_ref().unwrap();
    assert!(pv_te.is_preview, "Preview flag must be true");
    assert_eq!(
        pv_te.overall_status, "fail",
        "Zero upside allowance fails S$350.27 rebound cost"
    );
    let pv_link = prev.deep_link_path.as_deref().unwrap_or("");
    assert!(
        pv_link.contains("preview=1") && pv_link.contains("limits="),
        "Preview deep link must carry preview=1&limits=...: {pv_link}"
    );
    // Re-read saved v3: still PASS (S$680 / S$360), unaffected by preview!
    let check_saved = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("saved unchanged");
    assert_eq!(
        check_saved
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .overall_status,
        "pass"
    );
    assert_eq!(
        check_saved
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .settings_version,
        3
    );

    // --- Remove 1 rule, then Undo -> restores 2 rules ---
    let rem = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "remove".to_string(),
                rules: Vec::new(),
                rule_id: Some("rebound_upside_cap".to_string()),
                expected_settings_version: Some(3),
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .expect("remove rebound cap");
    assert_eq!(rem.threshold_evaluation.as_ref().unwrap().rules.len(), 1);
    assert_eq!(
        rem.threshold_evaluation.as_ref().unwrap().settings_version,
        4
    );

    let undone = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "undo".to_string(),
                rules: Vec::new(),
                rule_id: None,
                expected_settings_version: Some(4),
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await
    .expect("undo remove");
    assert_eq!(undone.threshold_evaluation.as_ref().unwrap().rules.len(), 2);

    // --- Blank / empty replace_all must NOT silently delete active limits ---
    let bad_replace = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            threshold_mutation: Some(ThresholdRuleMutation {
                op: "replace_all".to_string(),
                rules: Vec::new(),
                rule_id: None,
                expected_settings_version: None,
                is_preview: false,
            }),
            persist: true,
            ..Default::default()
        },
    )
    .await;
    assert!(
        bad_replace.is_err(),
        "Empty replace_all must be rejected, never silently clear"
    );

    // --- Ambiguous NL limit edit clarifies without mutating saved state ---
    let ambig = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Change the limit to S$360".to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("ambiguous limit edit");
    assert!(
        ambig.clarification.is_some(),
        "Ambiguous limit edit must trigger clarification without mutating state"
    );
    let after_ambig = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("recheck after ambiguity");
    assert_eq!(
        after_ambig
            .threshold_evaluation
            .as_ref()
            .unwrap()
            .rules
            .len(),
        2
    );

    // --- Missing Rebound with Known Failure vs Incomplete Coverage ---
    let runs_5 = make_phase78_six_runs("an_p78_miss")[0..5].to_vec(); // Drops G!
    let m_fail = build_matched_matrix_with_context(
        &runs_5,
        Some("anrun_a"),
        &[rule_floor(690.0, "SGD"), rule_cap(360.0, "SGD")],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("5-case matrix with known floor failure");
    let te_fail = m_fail.threshold_evaluation.as_ref().unwrap();
    assert_eq!(
        te_fail.overall_status, "fail",
        "Known floor failure must report FAIL even with missing rebound"
    );
    assert!(te_fail.has_known_failure_with_incomplete_coverage);
    assert_eq!(te_fail.failed_checks_count, 1);
    assert_eq!(te_fail.not_evaluable_checks_count, 1);

    let m_inc = build_matched_matrix_with_context(
        &runs_5,
        Some("anrun_a"),
        &[rule_floor(650.0, "SGD"), rule_cap(360.0, "SGD")],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("5-case matrix incomplete");
    let te_inc = m_inc.threshold_evaluation.as_ref().unwrap();
    assert_eq!(te_inc.overall_status, "incomplete");
    assert!(!te_inc.has_known_failure_with_incomplete_coverage);

    // --- Archived Phase 77 Sub-Cent Borderline (S$349.5609425 vs S$349.56) NEVER prints S$0.00! ---
    let archived_runs = make_archived_borderline_six_runs("an_p77_archived");
    for lang in ["en", "ja"] {
        let m_border = build_matched_matrix_with_context(
            &archived_runs,
            Some("anrun_a"),
            &[rule_floor(650.0, "SGD"), rule_cap(349.56, "SGD")],
            &ThresholdEvalContext::default(),
            "SGD",
            lang,
        )
        .expect("archived borderline matrix");
        let te = m_border.threshold_evaluation.as_ref().unwrap();
        assert_eq!(
            te.overall_status, "fail",
            "Unrounded 349.5609425 > 349.56 must FAIL"
        );
        assert!(
            !te.headline.contains("by S$0.00.")
                && !te.headline.contains("by S$0.00 ")
                && !te.headline.contains("S$0.00超過"),
            "Borderline headline ({lang}) must NEVER print rounded-to-zero S$0.00 excess: {}",
            te.headline
        );
        if lang == "en" {
            assert!(
                te.headline.contains("less than S$0.01"),
                "EN borderline headline must say 'less than S$0.01': {}",
                te.headline
            );
        } else {
            assert!(
                te.headline.contains("S$0.01未満"),
                "JA borderline headline must say 'S$0.01未満': {}",
                te.headline
            );
        }
        let reb_chk = te
            .checks
            .iter()
            .find(|c| c.kind == "max_upside_cost")
            .unwrap();
        assert_eq!(reb_chk.status, "fail");
        assert!(
            reb_chk.observed_display.contains("349.5609"),
            "Borderline observed display must expand digits: {}",
            reb_chk.observed_display
        );
        assert!(
            !reb_chk.margin_display.ends_with("S$0.00"),
            "Borderline margin must not collapse to S$0.00: {}",
            reb_chk.margin_display
        );
    }

    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

fn next_permutation(a: &mut [usize]) -> bool {
    let n = a.len();
    if n < 2 {
        return false;
    }
    let mut i = n - 2;
    while a[i] >= a[i + 1] {
        if i == 0 {
            return false;
        }
        i -= 1;
    }
    let mut j = n - 1;
    while a[j] <= a[i] {
        j -= 1;
    }
    a.swap(i, j);
    a[i + 1..].reverse();
    true
}

/// 3. Feasible Position Sizing: NL prompt + Independent 10,001-Point Exhaustive Grid Cross-Check
/// across all fixtures + ALL 720 (6!) Input Orderings.
#[tokio::test]
async fn section3_feasible_sizing_exhaustive_10001_grid_and_all_720_permutations() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase78_state(gemini_calls.clone());
    let (th, cmp_id, runs) = seed_phase78_comparison(&state, "an_p78_s3").await;

    // --- Exact Phase 78 Sizing Prompt via ask_analysis ---
    let prompt = "Using only these six cases, what range of PLTR trims would save at least S$650 in each sell-off while giving up at most S$350 in the rebound? Show the smallest trim in increments of 0.01% of the holding. No new runs.";
    let res = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: prompt.to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("sizing ask");
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&th.analysis_id))
            .await
            .unwrap()
            .len(),
        6,
        "Sizing from pinned data must create 0 new runs"
    );
    let ps = res
        .comparison
        .as_ref()
        .and_then(|c| c.position_sizing.as_ref())
        .expect("position_sizing present");
    assert_eq!(ps.status, "feasible");
    assert_eq!(ps.verification_basis, "pinned_additive_verified");
    assert!((ps.continuous_min.unwrap() - 9.522409255).abs() < 1e-4);
    assert!((ps.continuous_max.unwrap() - 9.992421849).abs() < 1e-4);
    assert!((ps.discrete_min.unwrap() - 9.53).abs() < 1e-9);
    assert!((ps.discrete_max.unwrap() - 9.99).abs() < 1e-9);
    let lo_b = ps
        .lower_binding_constraint
        .as_ref()
        .expect("lower binding constraint");
    assert_eq!(lo_b.kind, "min_savings");
    assert!((lo_b.continuous_size.unwrap() - 9.522409255).abs() < 1e-4);
    assert!(
        lo_b.market_label.contains("Edited") || lo_b.market_label.contains("Rates"),
        "Lower bound set by edited sell-off: {}",
        lo_b.market_label
    );
    let hi_b = ps
        .upper_binding_constraint
        .as_ref()
        .expect("upper binding constraint");
    assert_eq!(hi_b.kind, "max_upside_cost");
    assert!((hi_b.continuous_size.unwrap() - 9.992421849).abs() < 1e-4);
    assert!(
        hi_b.market_label.to_ascii_lowercase().contains("rebound"),
        "Upper bound set by rebound: {}",
        hi_b.market_label
    );
    let rec = ps.recommended_point.as_ref().expect("recommended 9.53%");
    assert!((rec.size_value - 9.53).abs() < 1e-9);
    assert!(rec.feasible);
    assert!((rec.new_ticker_weight_pct - 27.141).abs() < 1e-6);
    assert!((rec.new_proceeds_weight_pct - 2.859).abs() < 1e-6);
    let effs: Vec<f64> = rec
        .per_market_effects
        .iter()
        .map(|e| e.delta_reporting.unwrap())
        .collect();
    assert!((effs[0] - 664.467362).abs() < 1e-3);
    assert!((effs[1] - 650.518144).abs() < 1e-3);
    assert!((effs[2] - (-333.802961)).abs() < 1e-3);
    // Adjacent excluded: 9.52% (S$649.84) and 10.00% (S$350.27)
    let adj_lo = ps
        .adjacent_excluded
        .iter()
        .find(|a| (a.size_value - 9.52).abs() < 1e-6)
        .expect("9.52% adjacent excluded");
    assert!(!adj_lo.feasible);
    assert!((adj_lo.per_market_effects[1].delta_reporting.unwrap() - 649.835544).abs() < 1e-3);
    let adj_hi = ps
        .adjacent_excluded
        .iter()
        .find(|a| (a.size_value - 10.00).abs() < 1e-6)
        .expect("10.00% adjacent excluded");
    assert!(!adj_hi.feasible);
    assert!(
        (adj_hi.per_market_effects[2].delta_reporting.unwrap().abs() - 350.265436).abs() < 1e-3
    );

    // --- Independent 10,001-Point Brute-Force Grid Cross-Check (0.00%..=100.00%, step 0.01%) ---
    let matrix = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("matrix");

    let check_against_10001_grid = |floor_sgd: f64, cap_sgd: f64, expected: Option<(f64, f64)>| {
        let rules = vec![rule_floor(floor_sgd, "SGD"), rule_cap(cap_sgd, "SGD")];
        let req = PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            objective: "smallest_change".to_string(),
            ..Default::default()
        };
        let out = compute_feasible_position_size(
            &runs,
            &matrix,
            &rules,
            &req,
            Some(&cmp_id),
            "SGD",
            "en",
        );

        let mut brute_feasible = Vec::new();
        for step in 0..=10_000_u32 {
            let x = (step as f64) * 0.01;
            let scale = x / 10.0;
            let e0 = EFF_ORIG_SGD * scale;
            let e1 = EFF_EDIT_SGD * scale;
            let e2 = EFF_REBOUND_SGD * scale;
            if e0 + 1e-9 >= floor_sgd && e1 + 1e-9 >= floor_sgd && (-e2) <= cap_sgd + 1e-9 {
                brute_feasible.push(x);
            }
        }
        match expected {
            Some((exp_lo, exp_hi)) => {
                assert_eq!(out.status, "feasible");
                assert!(!brute_feasible.is_empty());
                assert!((brute_feasible[0] - exp_lo).abs() < 1e-9);
                assert!((*brute_feasible.last().unwrap() - exp_hi).abs() < 1e-9);
                assert!((out.discrete_min.unwrap() - brute_feasible[0]).abs() < 1e-9);
                assert!((out.discrete_max.unwrap() - *brute_feasible.last().unwrap()).abs() < 1e-9);
            }
            None => {
                assert_eq!(out.status, "infeasible");
                assert!(brute_feasible.is_empty());
                assert!(!out.relaxation_suggestions.is_empty());
                for rel in &out.relaxation_suggestions {
                    let x = rel.resulting_size_value;
                    let scale = x / 10.0;
                    let (f_eff, c_eff) = if rel.rule_id.contains("rebound") {
                        (floor_sgd, rel.suggested_limit_value)
                    } else {
                        (rel.suggested_limit_value, cap_sgd)
                    };
                    assert!(
                        EFF_ORIG_SGD * scale + 1e-9 >= f_eff
                            && EFF_EDIT_SGD * scale + 1e-9 >= f_eff
                            && (-EFF_REBOUND_SGD * scale) <= c_eff + 1e-9,
                        "Relaxation must restore feasibility at {x}%: {rel:?}"
                    );
                }
            }
        }
        out
    };

    check_against_10001_grid(650.0, 350.0, Some((9.53, 9.99)));
    check_against_10001_grid(690.0, 360.0, Some((10.11, 10.27)));
    let infeas = check_against_10001_grid(650.0, 300.0, None);
    assert_eq!(infeas.relaxation_suggestions.len(), 2);
    check_against_10001_grid(0.0, 0.0, Some((0.0, 0.0)));
    check_against_10001_grid(100.0, 0.0, None);

    // Cross-check weight_pp and cash units against exhaustive brute force
    for (unit, scale_to_pct, max_steps, step_sz) in [
        ("weight_pp", 100.0 / 30.0, 3000_u32, 0.01_f64),
        ("cash", 100.0 / 30_000.0, 3000_u32, 10.0_f64),
    ] {
        let rules = vec![rule_floor(650.0, "SGD"), rule_cap(350.0, "SGD")];
        let req = PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: unit.to_string(),
            increment: Some(step_sz),
            objective: "smallest_change".to_string(),
            ..Default::default()
        };
        let out = compute_feasible_position_size(
            &runs,
            &matrix,
            &rules,
            &req,
            Some(&cmp_id),
            "SGD",
            "en",
        );
        let mut brute = Vec::new();
        for k in 0..=max_steps {
            let u = (k as f64) * step_sz;
            let pct = u * scale_to_pct;
            let s = pct / 10.0;
            if EFF_ORIG_SGD * s + 1e-9 >= 650.0
                && EFF_EDIT_SGD * s + 1e-9 >= 650.0
                && (-EFF_REBOUND_SGD * s) <= 350.0 + 1e-9
            {
                brute.push(u);
            }
        }
        assert_eq!(out.status, "feasible", "unit={unit}");
        assert!(
            (out.discrete_min.unwrap() - brute[0]).abs() < 1e-6,
            "unit={unit}"
        );
        assert!(
            (out.discrete_max.unwrap() - *brute.last().unwrap()).abs() < 1e-6,
            "unit={unit}"
        );
    }

    // --- Genuine Tie & Zero-Slope Verification ---
    let mut tied_runs = make_phase78_six_runs("an_p78_tie").to_vec();
    tied_runs[1].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] =
        tied_runs[0].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"].clone();
    let sum_b: f64 = tied_runs[1].payload["portfolio_pnl"]["by_ticker_total"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_f64().unwrap())
        .sum();
    tied_runs[1].payload["portfolio_pnl"]["total_pnl"] = json!(sum_b);
    tied_runs[3].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] =
        tied_runs[2].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"].clone();
    let sum_d: f64 = tied_runs[3].payload["portfolio_pnl"]["by_ticker_total"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_f64().unwrap())
        .sum();
    tied_runs[3].payload["portfolio_pnl"]["total_pnl"] = json!(sum_d);
    let tied_mat = build_matched_matrix_with_context(
        &tied_runs,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let tied_ps = compute_feasible_position_size(
        &tied_runs,
        &tied_mat,
        &[rule_floor(650.0, "SGD"), rule_cap(350.0, "SGD")],
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(tied_ps.status, "feasible");
    let binding_lowers = tied_ps
        .all_bounds
        .iter()
        .filter(|b| b.bound_side == "lower" && b.is_binding)
        .count();
    assert_eq!(
        binding_lowers, 2,
        "Genuine tie across both sell-offs must mark BOTH lower bounds as binding: {:?}",
        tied_ps.all_bounds
    );

    // Zero slope on a sell-off market with positive floor -> infeasible!
    let mut zero_runs = make_phase78_six_runs("an_p78_zero").to_vec();
    zero_runs[0].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] = json!(0.0);
    zero_runs[0].payload["portfolio_pnl"]["total_pnl"] = json!(-0.0640 - 0.0320 - 0.0164);
    zero_runs[2].payload["portfolio_pnl"]["by_ticker_total"]["PLTR"] = json!(0.0);
    zero_runs[2].payload["portfolio_pnl"]["total_pnl"] = json!(-0.0640 - 0.0320 - 0.0164);
    let zero_mat = build_matched_matrix_with_context(
        &zero_runs,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let zero_ps = compute_feasible_position_size(
        &zero_runs,
        &zero_mat,
        &[rule_floor(100.0, "SGD")],
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(
        zero_ps.status, "infeasible",
        "Zero slope cannot meet positive floor"
    );

    // --- ALL 720 (6!) Permutations through real compute_comparison_set ---
    let mut idx = [0usize, 1, 2, 3, 4, 5];
    let mut perm_count = 0usize;
    let rules_650_350 = vec![rule_floor(650.0, "SGD"), rule_cap(350.0, "SGD")];
    let sizing_req = PositionSizingRequest {
        ticker: Some("PLTR".to_string()),
        proceeds_ticker: Some("CASH-USD".to_string()),
        size_unit: "pct_of_holding".to_string(),
        increment: Some(0.01),
        objective: "smallest_change".to_string(),
        ..Default::default()
    };
    loop {
        let ordered: Vec<AnalysisRunRecord> = idx.iter().map(|&i| runs[i].clone()).collect();
        let cmp = compute_comparison_set(
            &ordered,
            None,
            None,
            &CompareRequestOptions {
                display_currency: Some("SGD".to_string()),
                reference_run_id: Some("anrun_a".to_string()),
                comparison_mode: Some("matrix".to_string()),
                threshold_rules: rules_650_350.clone(),
                sizing_request: Some(sizing_req.clone()),
                settings_version: 1,
                lang: "en".to_string(),
                ..Default::default()
            },
        )
        .expect("permutation comparison");
        let p = cmp.position_sizing.as_ref().expect("sizing on perm");
        assert_eq!(p.status, "feasible");
        assert!((p.discrete_min.unwrap() - 9.53).abs() < 1e-9);
        assert!((p.discrete_max.unwrap() - 9.99).abs() < 1e-9);
        let te = cmp.threshold_evaluation.as_ref().expect("te on perm");
        assert_eq!(te.overall_status, "fail"); // 10% trim costs S$350.27 > S$350
        perm_count += 1;
        if !next_permutation(&mut idx) {
            break;
        }
    }
    assert_eq!(
        perm_count, 720,
        "Must exhaustively test all 6! = 720 permutations"
    );
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// 4. Guardrails & Alternate Topologies: unsupported shares/lots on weight-only book,
/// non-zero proceeds return rejection, alternate ticker (NVDA), 3x2 matrix, reversed reference, JPY/USD.
#[tokio::test]
async fn section3_sizing_guardrails_edge_cases_and_alternate_topologies() {
    let runs = make_phase78_six_runs("an_p78_s4").to_vec();
    let mat = build_matched_matrix_with_context(
        &runs,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let rules = vec![rule_floor(650.0, "SGD"), rule_cap(350.0, "SGD")];

    // 1. Shares / lots on weight-only book MUST NOT fabricate share counts
    for unit in ["shares", "lots"] {
        let out = compute_feasible_position_size(
            &runs,
            &mat,
            &rules,
            &PositionSizingRequest {
                ticker: Some("PLTR".to_string()),
                proceeds_ticker: Some("CASH-USD".to_string()),
                size_unit: unit.to_string(),
                increment: Some(1.0),
                allow_new_runs: false,
                ..Default::default()
            },
            None,
            "SGD",
            "en",
        );
        assert_eq!(
            out.status, "unsupported",
            "{unit} on weight-only book must be unsupported"
        );
        assert!(!out.preconditions.passed);
        assert!(out.recommended_point.is_none());
    }

    // 2. Non-zero proceeds return violates additive zero-return cash precondition (never blindly linearize!)
    let mut non_zero_cash = make_phase78_six_runs("an_p78_nzc").to_vec();
    non_zero_cash[2].payload["portfolio_pnl"]["by_ticker_total"]["CASH-USD"] = json!(0.0025);
    non_zero_cash[2].payload["portfolio_pnl"]["total_pnl"] = json!(
        non_zero_cash[2].payload["portfolio_pnl"]["total_pnl"]
            .as_f64()
            .unwrap()
            + 0.0025
    );
    let nzc_mat = build_matched_matrix_with_context(
        &non_zero_cash,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let nzc_out = compute_feasible_position_size(
        &non_zero_cash,
        &nzc_mat,
        &rules,
        &PositionSizingRequest {
            ticker: Some("PLTR".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            allow_new_runs: false,
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(nzc_out.status, "unsupported");
    assert!(!nzc_out.preconditions.passed);
    assert!(
        nzc_out
            .preconditions
            .reasons
            .iter()
            .any(|r| r.contains("CASH-USD") || r.contains("non-zero") || r.contains("additive")),
        "Failed precondition must name the broken linearity assumption: {:?}",
        nzc_out.preconditions.reasons
    );

    // 3. Alternate ticker (NVDA 10% trim -> CASH-USD) works generically with zero PLTR hardcoding
    let nvda_full = full_weights();
    let nvda_trim = vec![
        ("PLTR", 0.30),
        ("NVDA", 0.27),
        ("MSFT", 0.25),
        ("VTI", 0.15),
        ("CASH-USD", 0.03),
    ];
    let nvda_runs = vec![
        build_run(
            "an_nvda",
            "nv_a",
            None,
            "AI capex unwind",
            AnalysisOperationKind::Origin,
            nvda_full.clone(),
            shocks_ai_capex(),
            vec![],
            vec![
                ("PLTR", -0.05),
                ("NVDA", -0.060),
                ("MSFT", -0.03),
                ("VTI", -0.01),
            ],
            "2026-12-07",
        ),
        build_run(
            "an_nvda",
            "nv_c",
            Some("nv_a"),
            "AI capex · NVDA trim",
            AnalysisOperationKind::Branch,
            nvda_trim.clone(),
            shocks_ai_capex(),
            vec![],
            vec![
                ("PLTR", -0.05),
                ("NVDA", -0.054),
                ("MSFT", -0.03),
                ("VTI", -0.01),
                ("CASH-USD", 0.0),
            ],
            "2026-12-07",
        ),
        build_run(
            "an_nvda",
            "nv_f",
            Some("nv_a"),
            "Synthetic rebound",
            AnalysisOperationKind::Branch,
            nvda_full,
            shocks_synthetic_rebound(),
            vec![],
            vec![
                ("PLTR", 0.02),
                ("NVDA", 0.030),
                ("MSFT", 0.015),
                ("VTI", 0.008),
            ],
            "2026-12-07",
        ),
        build_run(
            "an_nvda",
            "nv_g",
            Some("nv_f"),
            "Synthetic rebound · NVDA trim",
            AnalysisOperationKind::Branch,
            nvda_trim,
            shocks_synthetic_rebound(),
            vec![],
            vec![
                ("PLTR", 0.02),
                ("NVDA", 0.027),
                ("MSFT", 0.015),
                ("VTI", 0.008),
                ("CASH-USD", 0.0),
            ],
            "2026-12-07",
        ),
    ];
    let nvda_mat = build_matched_matrix_with_context(
        &nvda_runs,
        Some("nv_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .unwrap();
    let nvda_ps = compute_feasible_position_size(
        &nvda_runs,
        &nvda_mat,
        &[rule_floor(540.0, "SGD"), rule_cap(300.0, "SGD")],
        &PositionSizingRequest {
            ticker: Some("NVDA".to_string()),
            proceeds_ticker: Some("CASH-USD".to_string()),
            size_unit: "pct_of_holding".to_string(),
            increment: Some(0.01),
            ..Default::default()
        },
        None,
        "SGD",
        "en",
    );
    assert_eq!(nvda_ps.status, "feasible");
    assert_eq!(nvda_ps.ticker, "NVDA");
    assert!((nvda_ps.discrete_min.unwrap() - 9.00).abs() < 1e-9);
    assert!((nvda_ps.discrete_max.unwrap() - 10.00).abs() < 1e-9);

    // 4. 3x2 Comparison (3 portfolios × 2 markets) + Reversed Reference (anrun_c) + JPY/USD currencies
    let trim20 = vec![
        ("PLTR", 0.24),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", 0.15),
        ("CASH-USD", 0.06),
    ];
    let mut runs_3x2 = vec![
        runs[0].clone(),
        runs[1].clone(),
        runs[2].clone(),
        runs[3].clone(),
    ];
    runs_3x2.push(build_run(
        "an_3x2",
        "anrun_h",
        Some("anrun_a"),
        "AI capex · 20% trim",
        AnalysisOperationKind::Branch,
        trim20.clone(),
        shocks_ai_capex(),
        vec![],
        vec![
            ("PLTR", 0.8 * (-10.0 * EFF_ORIG_SGD / 100_000.0)),
            ("NVDA", -0.0640),
            ("MSFT", -0.0320),
            ("VTI", -0.0164),
            ("CASH-USD", 0.0),
        ],
        "2026-12-07",
    ));
    runs_3x2.push(build_run(
        "an_3x2",
        "anrun_i",
        Some("anrun_b"),
        "Rates & FX · 20% trim",
        AnalysisOperationKind::Branch,
        trim20,
        shocks_rates_fx_edit(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", 0.8 * (-10.0 * EFF_EDIT_SGD / 100_000.0)),
            ("NVDA", -0.0672),
            ("MSFT", -0.0294),
            ("VTI", -0.0165),
            ("CASH-USD", 0.0),
        ],
        "2026-12-07",
    ));
    let mat_3x2 = build_matched_matrix_with_context(
        &runs_3x2,
        Some("anrun_a"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("3x2 matrix");
    assert_eq!(mat_3x2.rows.len(), 3);
    assert_eq!(mat_3x2.cols.len(), 2);

    // Reversed reference (Trimmed C as reference): signs flip cleanly!
    let mat_rev = build_matched_matrix_with_context(
        &runs,
        Some("anrun_c"),
        &[],
        &ThresholdEvalContext::default(),
        "SGD",
        "en",
    )
    .expect("reversed reference");
    assert!(
        mat_rev.portfolio_effects_by_col[0].delta_reporting.unwrap() < -690.0,
        "Reversed reference must flip +697.24 to -697.24"
    );

    // Changed currencies (JPY and USD) convert FX consistently & preserve exact discrete % range!
    for ccy in ["JPY", "USD"] {
        let cmp_c = compute_comparison_set(
            &runs,
            None,
            None,
            &CompareRequestOptions {
                display_currency: Some(ccy.to_string()),
                reference_run_id: Some("anrun_a".to_string()),
                comparison_mode: Some("matrix".to_string()),
                threshold_rules: vec![rule_floor(650.0, "SGD"), rule_cap(350.0, "SGD")],
                sizing_request: Some(PositionSizingRequest {
                    ticker: Some("PLTR".to_string()),
                    proceeds_ticker: Some("CASH-USD".to_string()),
                    size_unit: "pct_of_holding".to_string(),
                    increment: Some(0.01),
                    ..Default::default()
                }),
                lang: "en".to_string(),
                ..Default::default()
            },
        )
        .expect("currency invariance");
        let ps_c = cmp_c.position_sizing.as_ref().unwrap();
        assert_eq!(ps_c.status, "feasible", "currency={ccy}");
        assert!(
            (ps_c.discrete_min.unwrap() - 9.53).abs() < 1e-9,
            "currency={ccy}"
        );
        assert!(
            (ps_c.discrete_max.unwrap() - 9.99).abs() < 1e-9,
            "currency={ccy}"
        );
    }
}

/// 5. Preview-then-Run Multi-Market Size Test (Preserving Locks & Original 6-Case Comparison),
/// Idempotent Deduplication, Quote-First Review ($0), Real MCP Schema Discovery & Widget Contract.
#[tokio::test]
async fn section4_multi_market_size_test_quote_first_review_and_mcp_discovery() {
    assert!(
        ANALYSIS_CATALOG_VERSION >= "2026-12-15.phase78.v1",
        "catalog version should be Phase 78+: {ANALYSIS_CATALOG_VERSION}"
    );
    assert!(
        ANALYSIS_WIDGET_RESOURCE_VERSION >= "2026-12-15.phase78.v1",
        "widget version should be Phase 78+: {ANALYSIS_WIDGET_RESOURCE_VERSION}"
    );

    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase78_state(gemini_calls.clone());
    let (th, cmp_id, _) = seed_phase78_comparison(&state, "an_p78_s5").await;
    let app = build_router(state.clone());
    let token = mint_admin_mcp_token(&app).await;

    // 1. Real MCP tools/list discovery checks compare_analyses schema fields & version
    let tools_list = mcp_rpc(&app, &token, "tools/list", json!({})).await;
    let tools = tools_list["tools"].as_array().expect("tools array");
    let cmp_tool = tools
        .iter()
        .find(|t| t["name"] == "compare_analyses")
        .expect("compare_analyses tool");
    let props = cmp_tool["inputSchema"]["properties"]
        .as_object()
        .expect("compare_analyses properties");
    for required_prop in [
        "threshold_rules",
        "threshold_mutation",
        "sizing_request",
        "reference_run_id",
        "persist",
        "expected_settings_version",
        "is_preview",
    ] {
        assert!(
            props.contains_key(required_prop),
            "compare_analyses schema missing {required_prop}"
        );
    }

    // 2. Diagnostics reports 2026-12-15.phase78.v1 & Phase 78 capabilities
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

    // 3. Step A: NL "Test 9.53% in all three markets" returns preview ONLY (0 new runs!)
    let _preview_res = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Test 9.53% PLTR trim in all three markets".to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cmp_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("preview multi-market test");
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&th.analysis_id))
            .await
            .unwrap()
            .len(),
        6,
        "Preview must create 0 runs until explicitly confirmed"
    );

    // 4. Step B: Explicit rerun_analysis(mode="test_size_across_markets") via OAuth MCP
    let proposed_953 = json!({
        "PLTR": 0.27141,
        "NVDA": 0.30,
        "MSFT": 0.25,
        "VTI": 0.15,
        "CASH-USD": 0.02859
    });
    let exec1 = mcp_call(
        &app,
        &token,
        "rerun_analysis",
        json!({
            "run_id": "anrun_a",
            "comparison_id": cmp_id,
            "mode": "test_size_across_markets",
            "parent_run_ids": ["anrun_a", "anrun_b", "anrun_f"],
            "proposed_weights": proposed_953,
            "size_label": "Trim PLTR 9.53%",
            "reporting_currency": "SGD",
            "request_id": "req_p78_size_953"
        }),
    )
    .await;
    let sc1 = &exec1["structuredContent"];
    assert_eq!(sc1["operation_kind"], "branch");
    assert_eq!(sc1["original_comparison_id"], cmp_id);
    assert_eq!(sc1["partial_failures"].as_array().unwrap().len(), 0);
    let created_ids: Vec<String> = sc1["created_run_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        created_ids.len(),
        3,
        "Must create 3 child runs across all 3 markets: {sc1}"
    );
    let mut edit_run_opt = None;
    for cid in &created_ids {
        let r = state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, cid)
            .await
            .unwrap()
            .unwrap();
        assert!((r.holdings_weights["PLTR"] - 0.27141).abs() < 1e-5);
        assert!((r.holdings_weights["CASH-USD"] - 0.02859).abs() < 1e-5);
        if r.parent_run_id.as_deref() == Some("anrun_b") {
            edit_run_opt = Some(r);
        }
    }
    let edit_run = edit_run_opt.expect("child run for Rates & FX edit (parent anrun_b)");
    assert!(
        edit_run.locked_factors.iter().any(|f| f == "USDJPY")
            && edit_run.locked_factors.iter().any(|f| f == "TNX"),
        "Parent locks must be preserved on child run: {:?}",
        edit_run.locked_factors
    );

    // Original 6-case comparison membership MUST remain intact (still exact 6 runs)!
    let orig_cmp = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: Some(cmp_id.clone()),
            analysis_id: Some(th.analysis_id.clone()),
            persist: false,
            ..Default::default()
        },
    )
    .await
    .expect("original 6-case comparison intact");
    assert_eq!(orig_cmp.ordered_run_ids.len(), 6);

    // 5. Idempotent retry with same request_id returns 3 idempotent hits and creates 0 extra runs!
    let exec2 = mcp_call(
        &app,
        &token,
        "rerun_analysis",
        json!({
            "run_id": "anrun_a",
            "comparison_id": cmp_id,
            "mode": "test_size_across_markets",
            "parent_run_ids": ["anrun_a", "anrun_b", "anrun_f"],
            "proposed_weights": proposed_953,
            "size_label": "Trim PLTR 9.53%",
            "reporting_currency": "SGD",
            "request_id": "req_p78_size_953"
        }),
    )
    .await;
    assert_eq!(exec2["structuredContent"]["idempotent_hits"], 3);
    assert_eq!(
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&th.analysis_id))
            .await
            .unwrap()
            .len(),
        9,
    );

    // 6. Optional Quote-First Gemini Review ($0 spend, redacted scope) on the new child run
    let quote = mcp_call(
        &app,
        &token,
        "review_analysis",
        json!({
            "run_id": edit_run.run_id,
            "mode": "estimate",
            "focus_note": "Challenge correlations on the 9.53% trim with USDJPY and TNX locked"
        }),
    )
    .await;
    assert_eq!(quote["structuredContent"]["mode"], "estimate");
    assert_eq!(
        quote["structuredContent"]["redacted_scope"],
        "factor_shocks_and_market_stats_only"
    );
    assert!(quote["structuredContent"]["cost_quote"].is_object());
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);

    // 7. Embedded MCP Widget Resource Contract (zero external URLs + Phase 78 controls)
    let res = mcp_rpc(
        &app,
        &token,
        "resources/read",
        json!({ "uri": "ui://nami/analysis-chart.html" }),
    )
    .await;
    let html = res["contents"][0]["text"].as_str().expect("widget html");
    assert!(!html.contains("http://") && !html.contains("https://"));
    for marker in [
        "nami-sizing-svg",
        "mp-bound-lo",
        "mp-bound-hi",
        "mp-size-num",
        "mp-size-rng",
        "mp-btn-undo-limits",
        "test_size_across_markets",
    ] {
        assert!(html.contains(marker), "MCP widget missing marker: {marker}");
    }
}
