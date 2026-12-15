//! Phase 77: Multi-Market Scenario Trade-Offs, User-Defined Protection/Upside Limits,
//! Saved Comparison Membership Integrity, Honest Replay Verification, and Strict Factor Cutoffs.
//!
//! Covers the exact synthetic Release Test fixture (SGD 100,000, 4W, close 2026-12-11,
//! weekly factor bar 2026-12-07, completion disabled):
//!   Full portfolio:      PLTR 30%, NVDA 30%, MSFT 25%, VTI 15%
//!   Alternate portfolio: PLTR 27%, NVDA 30%, MSFT 25%, VTI 15%, CASH-USD 3%
//!
//!   Market                         Full P&L       Alternate P&L   Alt − Full      pp
//!   AI capex unwind (A, C)         −18,205.26     −17,509.12      +696.14         +0.696143
//!   Rates & FX edit (B, D)         −18,113.69     −17,432.38      +681.31         +0.681311
//!   Synthetic rebound (F, G)        +9,112.06      +8,762.50      −349.56         −0.349561
//!
//!   Distinct interactions:
//!     (D − B) − (C − A) = −S$14.83  (downturn-to-downturn)
//!     (G − F) − (C − A) = −S$1,045.70 (downturn-to-rebound)
//!     Rebound cost      =  S$349.56 (standalone −S$349.56)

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
    ComparisonThresholdRule, SelectionContext, ANALYSIS_CATALOG_VERSION,
    ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::portfolio::Portfolio;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{
    evaluate_shocks_for_portfolio, PredictiveRefreshSingleFlight, ScenarioEngineDeps,
    ScenarioSingleFlight,
};
use nami_server::analysis_compare::{
    compute_comparison_set, explain_comparison_mark, CompareRequestOptions,
};
use nami_server::analysis_matrix::build_matched_matrix_with_options;
use nami_server::analysis_nl::parse_analysis_prompt;
use nami_server::analysis_service::{
    ask_analysis, branch_stress_run_with_request_id, compute_input_pin_hash,
    load_reconciled_thread_with_runs, replay_analysis_run, resolve_comparison_view,
    AskAnalysisInput, ResolveComparisonInput, DEFAULT_ANALYSIS_OWNER,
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

/// Exact Release Test six-case fixture: A, B, C, D, F, G.
fn make_release_six_runs(analysis_id: &str) -> [AnalysisRunRecord; 6] {
    let now = Utc::now();
    let fx_rates = sgd_fx_rates();

    let build = |id: &str,
                 parent: Option<&str>,
                 label: &str,
                 op: AnalysisOperationKind,
                 weights: Vec<(&str, f64)>,
                 shocks: IndexMap<String, f64>,
                 locks: Vec<&str>,
                 by_tk: Vec<(&str, f64)>| {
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
            input_pin_hash: format!("pin_{id}"),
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
    };

    // A: AI Capex Unwind, Full book => -18,205.26 SGD (-0.18205260)
    let run_a = build(
        "anrun_a",
        None,
        "AI capex unwind",
        AnalysisOperationKind::Origin,
        full_weights(),
        shocks_ai_capex(),
        vec![],
        vec![
            ("PLTR", -0.06961430),
            ("NVDA", -0.06400000),
            ("MSFT", -0.03200000),
            ("VTI", -0.01643830),
        ],
    );
    // B: Rates & FX edit, Full book => -18,113.69 SGD (-0.18113690)
    let run_b = build(
        "anrun_b",
        Some("anrun_a"),
        "Rates and FX edit",
        AnalysisOperationKind::Branch,
        full_weights(),
        shocks_rates_fx_edit(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", -0.06813110),
            ("NVDA", -0.06716530),
            ("MSFT", -0.02935700),
            ("VTI", -0.01648350),
        ],
    );
    // C: AI Capex Unwind, Trimmed (-10% PLTR -> 3% CASH-USD) => -17,509.12 SGD (-0.17509117)
    let run_c = build(
        "anrun_c",
        Some("anrun_a"),
        "AI capex unwind · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_ai_capex(),
        vec![],
        vec![
            ("PLTR", -0.06265287),
            ("NVDA", -0.06400000),
            ("MSFT", -0.03200000),
            ("VTI", -0.01643830),
            ("CASH-USD", 0.0),
        ],
    );
    // D: Rates & FX edit, Trimmed => -17,432.38 SGD (-0.17432379)
    let run_d = build(
        "anrun_d",
        Some("anrun_b"),
        "Rates and FX edit · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_rates_fx_edit(),
        vec!["USDJPY", "TNX"],
        vec![
            ("PLTR", -0.06131799),
            ("NVDA", -0.06716530),
            ("MSFT", -0.02935700),
            ("VTI", -0.01648350),
            ("CASH-USD", 0.0),
        ],
    );
    // F: Synthetic rebound, Full book => +9,112.06 SGD (+0.09112060)
    let run_f = build(
        "anrun_f",
        Some("anrun_a"),
        "Synthetic rebound",
        AnalysisOperationKind::Branch,
        full_weights(),
        shocks_synthetic_rebound(),
        vec![],
        vec![
            ("PLTR", 0.03495610),
            ("NVDA", 0.03016450),
            ("MSFT", 0.01700000),
            ("VTI", 0.00900000),
        ],
    );
    // G: Synthetic rebound, Trimmed => +8,762.50 SGD (+0.08762499; G - F = -0.00349561 = -S$349.56)
    let run_g = build(
        "anrun_g",
        Some("anrun_f"),
        "Synthetic rebound · trim",
        AnalysisOperationKind::Branch,
        trim_weights(),
        shocks_synthetic_rebound(),
        vec![],
        vec![
            ("PLTR", 0.03146049),
            ("NVDA", 0.03016450),
            ("MSFT", 0.01700000),
            ("VTI", 0.00900000),
            ("CASH-USD", 0.0),
        ],
    );

    [run_a, run_b, run_c, run_d, run_f, run_g]
}

fn release_test_rules(max_rebound_cost_sgd: f64) -> Vec<ComparisonThresholdRule> {
    vec![
        ComparisonThresholdRule {
            rule_id: "min_save_selloff".to_string(),
            label: "Save >= S$650 in sell-offs".to_string(),
            kind: "min_savings".to_string(),
            market_run_ids: Vec::new(),
            market_col_keys: Vec::new(),
            market_role: Some("selloff".to_string()),
            portfolio_row_key: None,
            threshold_value: 650.0,
            currency: Some("SGD".to_string()),
            unit: "reporting_money".to_string(),
            ..Default::default()
        },
        ComparisonThresholdRule {
            rule_id: "max_cost_rebound".to_string(),
            label: format!("Give up <= S${max_rebound_cost_sgd:.0} in rebound"),
            kind: "max_upside_cost".to_string(),
            market_run_ids: Vec::new(),
            market_col_keys: Vec::new(),
            market_role: Some("rebound".to_string()),
            portfolio_row_key: None,
            threshold_value: max_rebound_cost_sgd,
            currency: Some("SGD".to_string()),
            unit: "reporting_money".to_string(),
            ..Default::default()
        },
    ]
}

/// Deterministic market fixture that intentionally emits a Monday 2026-12-14 bar whenever
/// `end` allows it (`end.is_none()` or `end > 2026-12-14`), so tests can prove strict
/// look-ahead exclusion (`<= 2026-12-11` -> factor date `2026-12-07`, NEVER `2026-12-14`!).
struct Phase77CutoffMarket;

impl Phase77CutoffMarket {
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
        let mkt = (Self::splitmix(777_u64.wrapping_add((step as u64) * 131)) - 0.5) * 0.04;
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
impl MarketDataProvider for Phase77CutoffMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        // Yahoo Finance contract: `end` is EXCLUSIVE (`date < end`), whereas `end == None`
        // returns bars up through Monday 2026-12-14 (simulating live feed after Monday open).
        let max_inclusive = match end {
            Some(e) => e - ChronoDuration::days(1),
            None => NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(),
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
        let end_d = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let start_d =
            start.unwrap_or(end_d - ChronoDuration::days(lookback_days.unwrap_or(15) as i64));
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
        let rows = dates
            .iter()
            .map(|_| tickers.iter().map(|tk| Self::base_price(tk)).collect())
            .collect();
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }
}

struct CountingNoCallGemini {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl GeminiTransport for CountingNoCallGemini {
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

fn build_phase77_state(gemini_calls: Arc<AtomicUsize>) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 5.0,
        daily_llm_run_cap: 20,
        public_base_url: Some("https://nami-test.example.org".to_string()),
        ..Config::default()
    };
    let market: Arc<dyn MarketDataProvider> = Arc::new(Phase77CutoffMarket);
    let store = Arc::new(InMemoryFirestoreStore::new());
    let deps = Arc::new(ScenarioEngineDeps {
        config: cfg.clone(),
        market,
        warm_cache: Arc::new(WarmCache::with_stores(None, None)),
        scenario_cache: Arc::new(InMemoryCache::new()),
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });
    let transport: Arc<dyn GeminiTransport> = Arc::new(CountingNoCallGemini {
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
        passcode_override: Some("phase77-admin-pass".to_string()),
        spa_config: SpaConfig::new(PathBuf::from("nonexistent-spa-dir")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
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
                        "client_name": "Phase 77 Test MCP Client",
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

    let verifier = "phase77-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun&state=st77&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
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
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=portfolio%3Aread+analytics%3Arun&state=st77&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp&csrf_token={csrf}&passcode=phase77-admin-pass&decision=approve"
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
        .unwrap()
        .to_string();
    let code = loc
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();

    let tok_form = format!(
        "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2Fnami-test.example.org%2Fmcp"
    );
    let tok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header(header::HOST, "nami-test.example.org")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(tok_form))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tok.status(), StatusCode::OK);
    let tok_json: Value =
        serde_json::from_slice(&to_bytes(tok.into_body(), usize::MAX).await.unwrap()).unwrap();
    tok_json["access_token"].as_str().unwrap().to_string()
}

async fn mcp_call(app: &axum::Router, token: &str, tool_name: &str, args: Value) -> Value {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": tool_name, "arguments": args }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(
        v.get("error").is_none(),
        "MCP tool {tool_name} returned JSON-RPC error: {v}"
    );
    v["result"].clone()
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

async fn seed_six_case_thread(
    state: &AppState,
    analysis_id: &str,
    ordered_indices: &[usize],
) -> (AnalysisThreadRecord, [AnalysisRunRecord; 6]) {
    let runs = make_release_six_runs(analysis_id);
    for r in &runs {
        state.store.save_analysis_run(r).await.unwrap();
    }
    let run_ids: Vec<String> = ordered_indices
        .iter()
        .map(|&i| runs[i].run_id.clone())
        .collect();
    let thread = AnalysisThreadRecord {
        analysis_id: analysis_id.to_string(),
        owner_id: DEFAULT_ANALYSIS_OWNER.to_string(),
        title: "Phase 77 Six-Case Release Fixture".to_string(),
        language: "en".to_string(),
        active_run_id: run_ids[0].clone(),
        active_chart_id: None,
        active_currency: "SGD".to_string(),
        run_ids,
        turns: Vec::new(),
        comparisons: Vec::new(),
        version: 1,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    let saved = state
        .store
        .save_analysis_thread(&thread, None)
        .await
        .unwrap();
    (saved, runs)
}

/// 1. Exact Release Test arithmetic, all 720 (6!) permutations invariant, EN & JA release prompts
///    (fail at S$300 cap by S$49.56, pass at S$350 cap by +S$0.44, incomplete when G missing),
///    zero new runs and zero paid AI calls.
#[tokio::test]
async fn release_test_en_ja_six_cases_thresholds_and_all_720_permutations() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase77_state(gemini_calls.clone());
    let runs = make_release_six_runs("an_p77_rel");
    let rules_300 = release_test_rules(300.0);

    // A. Prove ALL 720 (6!) permutations of [A, B, C, D, F, G] give identical economic results!
    let mut perm = vec![0usize, 1, 2, 3, 4, 5];
    let mut checked = 0usize;
    let baseline_ref_id = runs[0].run_id.as_str();
    loop {
        let ordered: Vec<AnalysisRunRecord> = perm.iter().map(|&i| runs[i].clone()).collect();
        let m = build_matched_matrix_with_options(
            &ordered,
            Some(baseline_ref_id),
            &rules_300,
            "SGD",
            "en",
        )
        .expect("2x3 matrix");
        assert_eq!(m.rows.len(), 2);
        assert_eq!(m.cols.len(), 3);
        assert_eq!(m.missing_cells_count, 0);
        assert!(m.conflicting_duplicates.is_empty());

        let mut effect_vals: Vec<f64> = m
            .portfolio_effects_by_col
            .iter()
            .map(|e| e.delta_reporting.expect("delta_reporting"))
            .collect();
        effect_vals.sort_by(|x, y| x.partial_cmp(y).unwrap());
        assert!((effect_vals[0] - (-349.561)).abs() < 0.02);
        assert!((effect_vals[1] - 681.311).abs() < 0.02);
        assert!((effect_vals[2] - 696.143).abs() < 0.02);

        // Verify neutral wording on negative rebound effect (NEVER "helped"!)
        let rebound_ef = m
            .portfolio_effects_by_col
            .iter()
            .find(|e| e.delta_reporting.unwrap_or(0.0) < 0.0)
            .expect("rebound effect");
        assert!(
            !rebound_ef
                .explanation
                .to_ascii_lowercase()
                .contains("helped"),
            "Rebound cost must never use unconditional 'helped' wording: {}",
            rebound_ef.explanation
        );

        // Distinct interactions: downturn-to-downturn (-14.83) and downturn-to-rebound (-1045.70)
        let inter_vals: Vec<f64> = m
            .interactions
            .iter()
            .filter_map(|it| it.delta_reporting)
            .collect();
        assert!(
            inter_vals.iter().any(|v| (*v - (-14.832)).abs() < 0.05),
            "Missing downturn-to-downturn interaction -14.83 in {:?}",
            inter_vals
        );
        assert!(
            inter_vals.iter().any(|v| (*v - (-1045.704)).abs() < 0.05),
            "Missing downturn-to-rebound interaction -1045.70 in {:?}",
            inter_vals
        );

        // Max regret: Full = 696.14, Trimmed = 349.56
        let full_sum = m
            .portfolio_summaries
            .iter()
            .find(|s| s.is_reference)
            .expect("ref summary");
        let alt_sum = m
            .portfolio_summaries
            .iter()
            .find(|s| !s.is_reference)
            .expect("alt summary");
        assert!((full_sum.max_regret_reporting.unwrap() - 696.143).abs() < 0.02);
        assert!((alt_sum.max_regret_reporting.unwrap() - 349.561).abs() < 0.02);

        // Threshold verdict at S$650 / S$300: FAIL by S$49.56
        let te = m.threshold_evaluation.as_ref().expect("threshold eval");
        assert_eq!(te.overall_status, "fail");
        assert!(
            te.headline.starts_with("No."),
            "Must lead with 'No.': {}",
            te.headline
        );
        assert!(te.headline.contains("696.14"));
        assert!(te.headline.contains("681.31"));
        assert!(te.headline.contains("349.56"));
        assert!(te.headline.contains("49.56"));

        checked += 1;
        if !next_permutation(&mut perm) {
            break;
        }
    }
    assert_eq!(
        checked, 720,
        "Must exhaustively test all 6! = 720 permutations"
    );

    // B. Raise only cap to S$350 -> PASS (margin +S$0.44)
    let rules_350 = release_test_rules(350.0);
    let m_pass =
        build_matched_matrix_with_options(&runs, Some(baseline_ref_id), &rules_350, "SGD", "en")
            .expect("pass matrix");
    let te_pass = m_pass.threshold_evaluation.as_ref().unwrap();
    assert_eq!(te_pass.overall_status, "pass");
    let reb_chk = te_pass
        .checks
        .iter()
        .find(|c| c.kind == "max_upside_cost")
        .unwrap();
    assert_eq!(reb_chk.status, "pass");
    assert!((reb_chk.margin.unwrap() - 0.439).abs() < 0.02);

    // C. Remove G (trimmed rebound missing) -> INCOMPLETE, missing case offer ($0), 0 new runs
    let runs_no_g: Vec<AnalysisRunRecord> = runs[0..5].to_vec();
    let m_inc = build_matched_matrix_with_options(
        &runs_no_g,
        Some(baseline_ref_id),
        &rules_300,
        "SGD",
        "en",
    )
    .expect("incomplete matrix");
    let te_inc = m_inc.threshold_evaluation.as_ref().unwrap();
    assert_eq!(te_inc.overall_status, "incomplete");
    assert!(
        !te_inc.missing_cases.is_empty(),
        "Incomplete check must surface explicit missing-case offer for trimmed rebound"
    );
    assert_eq!(te_inc.missing_cases[0].estimated_cost_usd, 0.0);

    // D. Live EN & JA Release Test prompts via `ask_analysis` in scrambled order [F,G,D,B,C,A]
    let (th, _) = seed_six_case_thread(&state, "an_p77_ask", &[4, 5, 3, 1, 2, 0]).await;
    let known = vec![
        "PLTR".to_string(),
        "NVDA".to_string(),
        "MSFT".to_string(),
        "VTI".to_string(),
        "CASH-USD".to_string(),
    ];
    let en_prompt = "Using these six cases only, does cutting PLTR by 10% of the position save at least S$650 in each sell-off while giving up at most S$300 in the rebound? Show the math. No new runs.";
    let parsed_en = parse_analysis_prompt(en_prompt, &known, None, None);
    assert!(parsed_en.show_math);
    assert!(parsed_en.use_existing_runs_only);
    assert_eq!(parsed_en.threshold_rules.len(), 2);

    let en_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: en_prompt.to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("EN release test ask");
    assert_eq!(
        en_resp.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert!(
        en_resp.answer_markdown.contains("No.")
            && en_resp.answer_markdown.contains("696.14")
            && en_resp.answer_markdown.contains("681.31")
            && en_resp.answer_markdown.contains("349.56")
            && en_resp.answer_markdown.contains("49.56"),
        "EN answer missing exact release-test numbers:\n{}",
        en_resp.answer_markdown
    );

    let ja_prompt = "選択した6ケースだけで、PLTRの保有量を10％減らすと、2つの下落シナリオでそれぞれ損失を650シンガポールドル以上抑え、反発時に失う利益を300シンガポールドル以内にできますか？ 計算の内訳も見せて。再計算はしないで。";
    let parsed_ja = parse_analysis_prompt(ja_prompt, &known, None, None);
    assert!(parsed_ja.show_math);
    assert!(parsed_ja.use_existing_runs_only);
    assert_eq!(parsed_ja.threshold_rules.len(), 2);

    let ja_resp = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: ja_prompt.to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            reporting_currency: Some("SGD".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("JA release test ask");
    assert_eq!(
        ja_resp.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );
    assert!(
        ja_resp.answer_markdown.contains("いいえ")
            && ja_resp.answer_markdown.contains("696.14")
            && ja_resp.answer_markdown.contains("681.31")
            && ja_resp.answer_markdown.contains("349.56")
            && ja_resp.answer_markdown.contains("49.56"),
        "JA answer missing exact release-test numbers:\n{}",
        ja_resp.answer_markdown
    );

    // Zero new runs created, zero paid AI calls
    let (th_after, _) =
        load_reconciled_thread_with_runs(&state, DEFAULT_ANALYSIS_OWNER, &th.analysis_id)
            .await
            .unwrap();
    assert_eq!(th_after.run_ids.len(), 6, "Must create 0 new runs");
    assert_eq!(
        gemini_calls.load(Ordering::SeqCst),
        0,
        "Must make $0 AI calls"
    );
}

/// 2. Section 1 Negative Tests:
///    - `visualize_analysis(comparison_id)` on saved [A, C, F, G] in EN & JA returns all 4 runs (NOT 2!)
///    - `visualize_analysis(run_id=A, baseline_run_id=A, compare_run_ids=[G, F, C], scenario_comparison)`
///      keeps A at index 0 as reference and shows G at +26.967763 pp vs A (NOT G as baseline!)
///    - Full scrambled [F, G, D, B, C, A] multi-step journey (save -> EN -> JA -> JPY -> focus F->G ->
///      return to all markets -> SGD -> reload) preserves all 6 IDs & hashes with 0 new runs.
#[tokio::test]
async fn section1_saved_comparison_membership_explicit_baseline_and_six_to_two_regression() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase77_state(gemini_calls.clone());
    let (th, runs) = seed_six_case_thread(&state, "an_p77_s1", &[4, 5, 3, 1, 2, 0]).await;
    let app = build_router(state.clone());
    let token = mint_admin_mcp_token(&app).await;

    // 1A. Save [A, C, F, G] as a matrix via MCP `compare_analyses`
    let cmp_4 = mcp_call(
        &app,
        &token,
        "compare_analyses",
        json!({
            "analysis_id": th.analysis_id,
            "run_ids": ["anrun_a", "anrun_c", "anrun_f", "anrun_g"],
            "comparison_mode": "matrix",
            "reporting_currency": "SGD",
            "persist": true,
            "language": "en"
        }),
    )
    .await;
    let cid_4 = cmp_4["structuredContent"]["comparison_id"]
        .as_str()
        .expect("saved comparison_id")
        .to_string();
    assert_eq!(
        cmp_4["structuredContent"]["ordered_run_ids"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // Call `visualize_analysis` by `comparison_id` in BOTH EN and JA -> MUST preserve all 4 runs!
    for lang in ["en", "ja"] {
        let viz = mcp_call(
            &app,
            &token,
            "visualize_analysis",
            json!({
                "analysis_id": th.analysis_id,
                "comparison_id": cid_4,
                "reporting_currency": "SGD",
                "language": lang
            }),
        )
        .await;
        let ordered = viz["structuredContent"]["ordered_run_ids"]
            .as_array()
            .expect("structuredContent.ordered_run_ids");
        assert_eq!(
            ordered.len(),
            4,
            "Negative test failed ({lang}): visualize_analysis(comparison_id) dropped saved runs: {ordered:?}"
        );
        assert_eq!(ordered[0], "anrun_a");
        assert_eq!(ordered[1], "anrun_c");
        assert_eq!(ordered[2], "anrun_f");
        assert_eq!(ordered[3], "anrun_g");
        let meta_ids = viz["_meta"]["chart_spec"]["comparison_bridge"]["ordered_run_ids"]
            .as_array()
            .expect("chart_spec ordered_run_ids");
        assert_eq!(meta_ids.len(), 4);
    }

    // 1B. Explicit baseline A on `scenario_comparison`: run_id=A, baseline_run_id=A, compare_run_ids=[G, F, C]
    let viz_base = mcp_call(
        &app,
        &token,
        "visualize_analysis",
        json!({
            "run_id": "anrun_a",
            "baseline_run_id": "anrun_a",
            "compare_run_ids": ["anrun_g", "anrun_f", "anrun_c"],
            "chart_type": "scenario_comparison",
            "reporting_currency": "SGD",
            "language": "en"
        }),
    )
    .await;
    let pts = viz_base["_meta"]["chart_spec"]["series"][0]["points"]
        .as_array()
        .expect("scenario_comparison points");
    assert_eq!(pts.len(), 4);
    assert_eq!(
        pts[0]["id"], "anrun_a",
        "Explicit baseline A must stay at index 0, got {:?}",
        pts
    );
    assert_eq!(pts[0]["is_reference"], true);
    let g_pt = pts.iter().find(|p| p["id"] == "anrun_g").expect("G point");
    let g_delta_pp = g_pt["pct_value"]
        .as_f64()
        .expect("G pct_value (delta vs baseline A)");
    // G (+8.762499%) minus A (-18.205260%) = +26.967759 pp, NEVER -26.97 pp!
    assert!(
        (g_delta_pp - 26.967759).abs() < 0.001,
        "G must be shown as +26.967759 pp vs explicit baseline A, got pct_value={g_delta_pp}"
    );
    let table_rows = viz_base["_meta"]["chart_spec"]["table_rows"]
        .as_array()
        .expect("table_rows");
    assert!(
        table_rows
            .iter()
            .any(|row| row.to_string().contains("+26.97 pp")),
        "Rendered table_rows must show +26.97 pp for G vs A: {table_rows:?}"
    );

    // 1C. Full scrambled [F, G, D, B, C, A] multi-step journey -> 0 overwrites, 0 new runs!
    let scrambled = vec![
        "anrun_f".to_string(),
        "anrun_g".to_string(),
        "anrun_d".to_string(),
        "anrun_b".to_string(),
        "anrun_c".to_string(),
        "anrun_a".to_string(),
    ];
    let saved_6 = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(th.analysis_id.clone()),
            run_ids: scrambled.clone(),
            reference_run_id: Some("anrun_a".to_string()),
            reporting_currency: Some("SGD".to_string()),
            comparison_mode: Some("matrix".to_string()),
            persist: true,
            language: Some("en".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("save 6-case comparison");
    let cid_6 = saved_6
        .comparison_id
        .clone()
        .expect("saved 6-case comparison_id");
    assert_eq!(saved_6.ordered_run_ids, scrambled);

    // Switch to JPY (persist=false)
    let jpy_view = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cid_6.clone()),
            reporting_currency: Some("JPY".to_string()),
            persist: false,
            language: Some("ja".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("JPY view");
    assert_eq!(jpy_view.ordered_run_ids, scrambled);
    assert_eq!(jpy_view.reporting_currency, "JPY");

    // Focus single rebound pair F -> G AND ask selection explanation (must NOT overwrite 6->2!)
    let focused_fg = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cid_6.clone()),
            baseline_run_id: Some("anrun_f".to_string()),
            target_run_id: Some("anrun_g".to_string()),
            reporting_currency: Some("SGD".to_string()),
            persist: false,
            language: Some("en".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("focus F->G");
    assert_eq!(focused_fg.ordered_run_ids, scrambled);
    assert_eq!(focused_fg.baseline_run_id.as_deref(), Some("anrun_f"));
    assert_eq!(focused_fg.target_run_id.as_deref(), Some("anrun_g"));

    let sel_follow = ask_analysis(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        AskAnalysisInput {
            prompt: "Explain PLTR in this comparison. Don't change my assumptions.".to_string(),
            analysis_id: Some(th.analysis_id.clone()),
            run_id: Some("anrun_g".to_string()),
            reporting_currency: Some("SGD".to_string()),
            selection_context: Some(SelectionContext {
                analysis_id: Some(th.analysis_id.clone()),
                run_id: Some("anrun_g".to_string()),
                chart_id: Some(focused_fg.chart.chart_id.clone()),
                chart_version: Some(1),
                mark_type: Some("comparison_delta_bar".to_string()),
                mark_id: Some("PLTR".to_string()),
                row_idx: None,
                col_idx: None,
                x_factor: None,
                x_shock_native: None,
                y_factor: None,
                y_shock_native: None,
                comparison_id: Some(cid_6.clone()),
                baseline_run_id: Some("anrun_f".to_string()),
                target_run_id: Some("anrun_g".to_string()),
            }),
            ..Default::default()
        },
    )
    .await
    .expect("selection follow-up");
    assert_eq!(
        sel_follow.operation_kind,
        AnalysisOperationKind::ExplainOrVisualize
    );

    // Reload saved comparison by ID -> ALL 6 runs in exact order, unchanged hashes, 0 new runs!
    let reloaded = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            analysis_id: Some(th.analysis_id.clone()),
            comparison_id: Some(cid_6.clone()),
            reporting_currency: Some("SGD".to_string()),
            persist: false,
            language: Some("en".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("reload 6-case");
    assert_eq!(
        reloaded.ordered_run_ids, scrambled,
        "Saved 6-case comparison must never degrade to 2 runs after follow-up selection/focus!"
    );
    let (th_final, final_runs) =
        load_reconciled_thread_with_runs(&state, DEFAULT_ANALYSIS_OWNER, &th.analysis_id)
            .await
            .unwrap();
    assert_eq!(th_final.run_ids.len(), 6);
    for orig in &runs {
        let found = final_runs.iter().find(|r| r.run_id == orig.run_id).unwrap();
        assert_eq!(found.input_pin_hash, orig.input_pin_hash);
    }
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

/// 3. Section 1 Persistence Integrity:
///    - Direct branch + concurrent `tokio::join!` branches record ALL children in `thread.run_ids`.
///    - Orphaned legacy run in store is repaired on `load_reconciled_thread_with_runs`.
///    - Reusing `request_id` with identical inputs returns idempotent hit; reusing with different
///      financial inputs returns `409 Conflict`.
#[tokio::test]
async fn section1_concurrent_branches_orphan_repair_and_request_id_conflict() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase77_state(gemini_calls);
    let (th, runs) = seed_six_case_thread(&state, "an_p77_persist", &[0]).await;
    let parent = &runs[0];

    // 3A. Concurrent branches under same analysis_id must never drop thread membership!
    let mut ov1 = IndexMap::new();
    ov1.insert("SPY".to_string(), -0.12);
    let mut ov2 = IndexMap::new();
    ov2.insert("XLK".to_string(), -0.22);
    let mut ov3 = IndexMap::new();
    ov3.insert("TNX".to_string(), 0.005);

    let empty_deltas: IndexMap<String, f64> = IndexMap::new();
    let (r1, r2, r3) = tokio::join!(
        branch_stress_run_with_request_id(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            parent,
            &ov1,
            &empty_deltas,
            &[],
            false,
            "Concurrent 1".to_string(),
            AnalysisOperationKind::Branch,
            "en",
            Some("req_conc_1"),
        ),
        branch_stress_run_with_request_id(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            parent,
            &ov2,
            &empty_deltas,
            &[],
            false,
            "Concurrent 2".to_string(),
            AnalysisOperationKind::Branch,
            "en",
            Some("req_conc_2"),
        ),
        branch_stress_run_with_request_id(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            parent,
            &ov3,
            &empty_deltas,
            &[],
            false,
            "Concurrent 3".to_string(),
            AnalysisOperationKind::Branch,
            "en",
            Some("req_conc_3"),
        ),
    );
    let (c1, _) = r1.expect("branch 1");
    let (c2, _) = r2.expect("branch 2");
    let (c3, _) = r3.expect("branch 3");

    let saved_th = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, &th.analysis_id)
        .await
        .unwrap()
        .unwrap();
    for cid in [&c1.run_id, &c2.run_id, &c3.run_id] {
        assert!(
            saved_th.run_ids.contains(cid),
            "Concurrent branch {cid} was lost from thread.run_ids: {:?}",
            saved_th.run_ids
        );
    }

    // 3B. Idempotent reuse with identical inputs returns exact same run_id
    let (c1_retry, _) = branch_stress_run_with_request_id(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        parent,
        &ov1,
        &IndexMap::new(),
        &[],
        false,
        "Concurrent 1".to_string(),
        AnalysisOperationKind::Branch,
        "en",
        Some("req_conc_1"),
    )
    .await
    .expect("idempotent retry");
    assert_eq!(c1_retry.run_id, c1.run_id);

    // 3C. Reusing same request_id with DIFFERENT shocks must return explicit 409 Conflict!
    let mut ov_conflict = IndexMap::new();
    ov_conflict.insert("SPY".to_string(), -0.25);
    let err = branch_stress_run_with_request_id(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        parent,
        &ov_conflict,
        &IndexMap::new(),
        &[],
        false,
        "Conflicting retry".to_string(),
        AnalysisOperationKind::Branch,
        "en",
        Some("req_conc_1"),
    )
    .await
    .expect_err("reusing request_id with different financial inputs must fail with 409");
    assert_eq!(err.status, StatusCode::CONFLICT);

    // 3D. Orphaned legacy run in store (present in runs, absent from thread.run_ids) gets repaired on read!
    let mut orphan = runs[4].clone();
    orphan.run_id = "anrun_orphan_f".to_string();
    state.store.save_analysis_run(&orphan).await.unwrap();
    let (healed_th, healed_runs) =
        load_reconciled_thread_with_runs(&state, DEFAULT_ANALYSIS_OWNER, &th.analysis_id)
            .await
            .unwrap();
    assert!(
        healed_th.run_ids.contains(&"anrun_orphan_f".to_string()),
        "Orphaned owner-scoped run must be repaired into thread.run_ids"
    );
    assert!(healed_runs.iter().any(|r| r.run_id == "anrun_orphan_f"));
}

/// 4. Section 2 Evidence Agreement:
///    - A->C PLTR formula uses `NAV_B * target_contrib - NAV_A * base_contrib` (-6,265.29 - (-6,961.43) = +696.14 SGD),
///      NOT shock-only formula when shocks are identical!
///    - Conflicting duplicates surface `status="conflict"` without silent overwrite.
///    - Missing P&L is never substituted with 0.0 and sorts strictly LAST.
///    - Slot 0 coverage warnings are checked (not skipped).
#[tokio::test]
async fn section2_pltr_formula_conflicts_missing_pnl_and_slot0_coverage() {
    let runs = make_release_six_runs("an_p77_s2");

    // 4A. A -> C PLTR explanation formula
    let cmp_ac = compute_comparison_set(
        &[runs[0].clone(), runs[2].clone()],
        Some("anrun_a"),
        Some("anrun_c"),
        &CompareRequestOptions {
            existing_comparison_id: Some("cmp_ac".to_string()),
            display_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            ..Default::default()
        },
    )
    .expect("A->C comparison");
    let (pltr_md, _) =
        explain_comparison_mark(&cmp_ac, "PLTR", "en").expect("PLTR mark explanation");
    assert!(
        pltr_md.contains("6,265.29") && pltr_md.contains("6,961.43") && pltr_md.contains("696.14"),
        "PLTR A->C explanation must show NAV*contrib subtraction (-6,265.29 - (-6,961.43) = +696.14), got:\n{pltr_md}"
    );
    assert!(
        !pltr_md.to_ascii_lowercase().contains("shock-only"),
        "Identical-shock allocation change must never claim shock-only formula: {pltr_md}"
    );

    // 4B. Conflicting duplicate cell (two different P&Ls for same Full + AI capex bucket)
    let mut dup_a = runs[0].clone();
    dup_a.run_id = "anrun_a_conflict".to_string();
    dup_a.payload["portfolio_pnl"]["total_pnl"] = json!(-0.150000);
    let m_conf = build_matched_matrix_with_options(
        &[runs[0].clone(), dup_a, runs[1].clone(), runs[2].clone()],
        Some("anrun_a"),
        &[],
        "SGD",
        "en",
    )
    .expect("matrix with conflict");
    assert!(
        !m_conf.conflicting_duplicates.is_empty(),
        "Conflicting duplicate cell must be surfaced"
    );
    assert!(
        m_conf
            .cells
            .iter()
            .any(|c| c.status == "conflict" && c.conflict_run_ids.len() == 2),
        "Conflicting cell must have status='conflict' and list both run IDs"
    );

    // 4C. Missing P&L run must NEVER substitute 0.0 and must sort strictly LAST!
    let mut missing_pnl_run = runs[4].clone();
    missing_pnl_run.run_id = "anrun_missing_pnl".to_string();
    missing_pnl_run.payload = json!({});
    let cmp_miss = compute_comparison_set(
        &[runs[0].clone(), runs[2].clone(), missing_pnl_run],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            ..Default::default()
        },
    )
    .expect("comparison with missing pnl");
    let ranking = cmp_miss.ranking.expect("ranking");
    let last_row = ranking.rows.last().unwrap();
    assert_eq!(
        last_row.run_id, "anrun_missing_pnl",
        "Missing P&L run must sort strictly LAST, not beat losses as 0.0!"
    );
    assert!(last_row.pnl_pct.is_none());

    // 4D. Slot 0 coverage/incomplete check must emit coverage warning!
    let mut incomplete_slot0 = runs[0].clone();
    incomplete_slot0.data_complete = Some(false);
    incomplete_slot0.excluded_balance_count = 1;
    let cmp_cov = compute_comparison_set(
        &[incomplete_slot0, runs[2].clone()],
        None,
        None,
        &CompareRequestOptions {
            display_currency: Some("SGD".to_string()),
            lang: "en".to_string(),
            ..Default::default()
        },
    )
    .expect("slot0 coverage cmp");
    assert!(
        !cmp_cov.coverage_warnings.is_empty(),
        "Slot 0 incomplete data must produce explicit coverage warning"
    );
}

/// 5. Section 3 Honest Replay Verification (all 5 statuses) & Strict Dec 11 vs Dec 14 Factor Cutoff.
#[tokio::test]
async fn section3_honest_replay_all_five_outcomes_and_dec11_factor_cutoff() {
    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase77_state(gemini_calls);
    let dec11 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();

    // 5A. Dec 11 factor cutoff must NEVER leak Monday 2026-12-14 weekly bar!
    let pf = Portfolio::new(
        "synth_dec11",
        "Synthetic Dec 11",
        full_weights()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        Some("SPY".to_string()),
    )
    .unwrap();
    let eval = evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &shocks_ai_capex(),
        None,
        false,
        4.0,
        Some(dec11),
    )
    .await
    .expect("dec11 eval");
    assert!(
        eval.factor_date.as_str() <= "2026-12-11",
        "Dec 11 valuation MUST NOT emit future factor bar date (got {})",
        eval.factor_date
    );
    assert_eq!(eval.factor_date, "2026-12-07");

    // Build an authentic stored run matching `eval` with real canonical `input_pin_hash`
    let mut base_run = make_release_six_runs("an_p77_replay")[0].clone();
    base_run.effective_factor_date = Some(eval.factor_date.clone());
    base_run.effective_factor_observation_end = Some(eval.factor_date.clone());
    base_run.payload["portfolio_pnl"] = json!(eval.pnl);
    base_run.input_pin_hash = compute_input_pin_hash(
        &base_run.holdings_weights,
        &base_run.factor_shocks,
        base_run.effective_pricing_date.as_deref(),
        base_run.effective_factor_date.as_deref(),
        &base_run.reporting_currency,
        base_run.analysis_kind,
    );

    // 5B-1: `verified_recomputation` on Stress AND on WhatIf!
    let (_, _, v_stress) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &base_run)
        .await
        .expect("replay stress");
    assert_eq!(v_stress.status, "verified_recomputation");
    assert!(v_stress.recomputed);
    assert_eq!(v_stress.input_hash_matched, Some(true));

    let mut whatif_run = base_run.clone();
    whatif_run.run_id = "anrun_whatif_exact".to_string();
    whatif_run.analysis_kind = AnalysisKind::WhatIf;
    whatif_run.input_pin_hash = compute_input_pin_hash(
        &whatif_run.holdings_weights,
        &whatif_run.factor_shocks,
        whatif_run.effective_pricing_date.as_deref(),
        whatif_run.effective_factor_date.as_deref(),
        &whatif_run.reporting_currency,
        whatif_run.analysis_kind,
    );
    let (_, _, v_whatif) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &whatif_run)
        .await
        .expect("replay whatif");
    assert_eq!(v_whatif.status, "verified_recomputation");
    assert!(v_whatif.recomputed);

    // 5B-2: `within_tolerance` (tiny 2e-7 rounding difference)
    let mut tol_run = base_run.clone();
    tol_run.payload["portfolio_pnl"]["total_pnl"] = json!(eval.pnl.total_pnl + 2e-7);
    let (_, _, v_tol) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &tol_run)
        .await
        .expect("replay within_tolerance");
    assert_eq!(v_tol.status, "within_tolerance");

    // 5B-3: `mismatch` on P&L divergence
    let mut bad_pnl = base_run.clone();
    bad_pnl.payload["portfolio_pnl"]["total_pnl"] = json!(eval.pnl.total_pnl + 0.025);
    let (_, _, v_bad_pnl) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &bad_pnl)
        .await
        .expect("replay bad pnl");
    assert_eq!(v_bad_pnl.status, "mismatch");

    // 5B-4a: `mismatch` when P&L matches identically (0.0 diff) BUT factor_date differs!
    let mut bad_date = base_run.clone();
    bad_date.effective_factor_date = Some("2026-12-14".to_string());
    let (_, _, v_bad_date) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &bad_date)
        .await
        .expect("replay bad factor date");
    assert_eq!(
        v_bad_date.status, "mismatch",
        "Matching P&L number alone must NOT pass when effective_factor_date mismatches!"
    );

    // 5B-4b: `mismatch` when P&L AND factor_date match identically BUT input_pin_hash differs!
    let mut bad_hash = base_run.clone();
    bad_hash.input_pin_hash = "tampered_pin_hash".to_string();
    let (_, _, v_bad_hash) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &bad_hash)
        .await
        .expect("replay tampered hash");
    assert_eq!(
        v_bad_hash.status, "mismatch",
        "Matching P&L number alone must NOT pass when input_pin_hash mismatches!"
    );
    assert_eq!(v_bad_hash.input_hash_matched, Some(false));

    // 5B-5: `unavailable_inputs` when stored P&L is missing (never falls back to 0.0!)
    let mut missing_pnl = base_run.clone();
    missing_pnl.payload = json!({});
    let (_, _, v_unavail) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &missing_pnl)
        .await
        .expect("replay missing pnl");
    assert_eq!(v_unavail.status, "unavailable_inputs");

    // 5B-6: `stored_only` for non-stress/what-if run kind (e.g. Risk)
    let mut risk_run = base_run.clone();
    risk_run.analysis_kind = AnalysisKind::Risk;
    let (_, _, v_stored) = replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &risk_run)
        .await
        .expect("replay stored_only");
    assert_eq!(v_stored.status, "stored_only");
    assert!(!v_stored.recomputed);
}

/// 6. Section 4 MCP Schema Parity, Diagnostics, Legacy Caller Compatibility & Embedded Widget Contract.
#[tokio::test]
async fn section4_mcp_version_diagnostics_legacy_callers_and_widget_contract() {
    assert!(
        ANALYSIS_CATALOG_VERSION >= "2026-12-15.phase77.v1",
        "catalog version should be Phase 77+: {ANALYSIS_CATALOG_VERSION}"
    );
    assert!(
        ANALYSIS_WIDGET_RESOURCE_VERSION >= "2026-12-15.phase77.v1",
        "widget version should be Phase 77+: {ANALYSIS_WIDGET_RESOURCE_VERSION}"
    );

    let gemini_calls = Arc::new(AtomicUsize::new(0));
    let state = build_phase77_state(gemini_calls);
    let (th, _) = seed_six_case_thread(&state, "an_p77_mcp", &[0, 1, 2, 3, 4, 5]).await;
    let app = build_router(state);
    let token = mint_admin_mcp_token(&app).await;

    // Diagnostics exposes Phase 77 catalog & capabilities
    let diag = mcp_call(
        &app,
        &token,
        "get_analysis",
        json!({ "action": "diagnostics" }),
    )
    .await;
    let sc = &diag["structuredContent"];
    assert_eq!(sc["catalog_version"], ANALYSIS_CATALOG_VERSION);
    assert_eq!(sc["resource_version"], ANALYSIS_WIDGET_RESOURCE_VERSION);

    // Legacy caller omitting optional Phase 77 parameters (no persist, no threshold_rules, no reference_run_id)
    let legacy_cmp = mcp_call(
        &app,
        &token,
        "compare_analyses",
        json!({
            "analysis_id": th.analysis_id,
            "baseline_run_id": "anrun_a",
            "target_run_id": "anrun_c",
            "reporting_currency": "SGD"
        }),
    )
    .await;
    assert_eq!(
        legacy_cmp["structuredContent"]["baseline_run_id"],
        "anrun_a"
    );
    assert_eq!(legacy_cmp["structuredContent"]["target_run_id"], "anrun_c");

    // Embedded widget resource has zero external URLs and contains all Phase 77 controls
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "resources/read",
                        "params": { "uri": "ui://nami/analysis-chart.html" }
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
    let html = body["result"]["contents"][0]["text"]
        .as_str()
        .expect("widget html");
    assert!(
        !html.contains("https://") && !html.contains("http://"),
        "Zero-external-CSP widget must contain zero http(s) URLs"
    );
    for sentinel in [
        "nami-tradeoff-svg",
        "mp-math-drawer",
        "mp-btn-return-all",
        "data-mp-missing",
        "What changed between markets?",
        "Minimax regret",
        "Portfolio diff (Alt − Ref)",
    ] {
        assert!(
            html.contains(sentinel),
            "Embedded widget HTML missing Phase 77 sentinel: {sentinel}"
        );
    }
}
