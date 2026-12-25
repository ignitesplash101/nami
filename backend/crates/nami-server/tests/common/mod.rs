//! Shared integration test harness for `nami-server` analysis, OAuth 2.1 + PKCE, and MCP suites.
//! Each integration test crate compiles `mod common;` independently, so unused helpers per binary
//! are expected.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, NaiveDate};
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::curated::{
    CuratedManifest, CuratedQaReport, CuratedSnapshotBundle, CURATED_SCHEMA_VERSION,
};
use nami_core::matrix::{CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix};
use nami_core::traits::{
    CuratedFactorStore, GeminiTransport, GenerateContentRequest, GenerateContentResponse,
    MarketDataProvider, UsageTokens,
};
use nami_core::universe::factor_universe_version;
use nami_data::{InMemoryCache, InMemoryCuratedFactorStore, InMemoryFirestoreStore, WarmCache};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

pub const TEST_HOST: &str = "nami-test.example.org";

pub fn sgd_fx_rates() -> IndexMap<String, f64> {
    let mut rates = IndexMap::new();
    rates.insert("USD".to_string(), 1.29760003);
    rates.insert("SGD".to_string(), 1.0);
    rates.insert("JPY".to_string(), 1.29760003 / 161.5599976);
    rates
}

pub fn shocks_ai_capex() -> IndexMap<String, f64> {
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

pub fn shocks_rates_fx_edit() -> IndexMap<String, f64> {
    let mut s = shocks_ai_capex();
    s.insert("USDJPY".into(), 0.92_f64.ln());
    s.insert("TNX".into(), 0.0030);
    s
}

pub fn shocks_synthetic_rebound() -> IndexMap<String, f64> {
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

pub fn full_weights() -> Vec<(&'static str, f64)> {
    vec![
        ("PLTR", 0.30),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", 0.15),
    ]
}

pub fn trim_weights() -> Vec<(&'static str, f64)> {
    vec![
        ("PLTR", 0.27),
        ("NVDA", 0.30),
        ("MSFT", 0.25),
        ("VTI", 0.15),
        ("CASH-USD", 0.03),
    ]
}

/// Zero-spend Gemini transport stub that counts accidental invocations cleanly.
pub struct CountingNoCallGemini {
    pub calls: Arc<AtomicUsize>,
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
            ..Default::default()
        })
    }

    async fn verify_ready(&self) -> nami_core::errors::Result<()> {
        Ok(())
    }
}

pub fn build_analysis_test_state(
    market: Arc<dyn MarketDataProvider>,
    transport: Arc<dyn GeminiTransport>,
    passcode: &str,
) -> AppState {
    let cfg = Config {
        interactive_analysis_enabled: true,
        predictive_stress_enabled: true,
        personal_wealth_enabled: false,
        daily_llm_cost_cap_usd: 5.0,
        daily_llm_run_cap: 20,
        public_base_url: Some(format!("https://{TEST_HOST}")),
        ..Config::default()
    };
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
        passcode_override: Some(passcode.to_string()),
        spa_config: SpaConfig::new(PathBuf::from("nonexistent-spa-dir")),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    }
}

/// Publishes a curated snapshot of the latest market date that holds the given weekly factor
/// returns and nothing else, and returns its date.
pub async fn publish_factor_returns(
    store: &InMemoryCuratedFactorStore,
    returns: TimeSeriesMatrix,
) -> String {
    let as_of = latest_market_date().format("%Y-%m-%d").to_string();
    let bundle = CuratedSnapshotBundle {
        manifest: CuratedManifest {
            schema_version: CURATED_SCHEMA_VERSION.to_string(),
            as_of_date: as_of.clone(),
            generated_at: format!("{as_of}T21:15:29Z"),
            published: true,
            lookback_weeks: returns.n_rows(),
            factor_count: returns.n_cols(),
            event_count: 0,
            fred_series_count: 0,
            fred_as_of_date: None,
            jgb_series_count: 0,
            jgb_as_of_date: None,
            factor_universe_version: factor_universe_version().to_string(),
            events_version: "without-events".to_string(),
            market_cache_version: nami_core::MARKET_CACHE_VERSION.to_string(),
            shrinkage_delta: None,
            cov_condition_number: None,
            cov_min_eigenvalue: None,
            storage_bytes_total: 0,
            artifacts: IndexMap::new(),
            qa: CuratedQaReport {
                passed: true,
                blocking_failures: Vec::new(),
                advisory_warnings: Vec::new(),
                checks: Vec::new(),
            },
        },
        factor_prices_weekly: returns.clone(),
        factor_returns_weekly: returns,
        factor_cov_156w: CovarianceMatrix {
            factors: Vec::new(),
            data: Vec::new(),
        },
        orthogonal_diagnostics: Vec::new(),
        event_returns_matrix: EventReturnsMatrix {
            event_ids: Vec::new(),
            factors: Vec::new(),
            rows: Vec::new(),
        },
        regime_indicators: None,
        macro_curves_fred: None,
        macro_curves_jgb: None,
        display_fx_rates: None,
    };
    store.publish_snapshot(&bundle).await.unwrap();
    as_of
}

pub async fn mint_admin_cookie(app: &axum::Router, passcode: &str) -> String {
    let unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "passcode": passcode }).to_string()))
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

pub async fn mint_oauth_token_with_scope(
    app: &axum::Router,
    passcode: &str,
    scope: &str,
) -> String {
    let reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/register")
                .header(header::HOST, TEST_HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_name": "Nami Test MCP Client",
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

    let verifier = "nami-shared-pkce-code-verifier-secret-string-0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let scope_q = scope.replace(':', "%3A").replace(' ', "+");
    let auth_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope={scope_q}&state=st_common&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2F{TEST_HOST}%2Fmcp"
                ))
                .header(header::HOST, TEST_HOST)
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
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope={scope_q}&state=st_common&code_challenge={challenge}&code_challenge_method=S256&resource=https%3A%2F%2F{TEST_HOST}%2Fmcp&csrf_token={csrf}&passcode={passcode}&decision=approve"
    );
    let auth_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(header::HOST, TEST_HOST)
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
                .header(header::HOST, TEST_HOST)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2F{TEST_HOST}%2Fmcp"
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

pub async fn mcp_rpc(app: &axum::Router, token: &str, method: &str, params: Value) -> Value {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, TEST_HOST)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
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
    let is_sse = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"));
    let raw = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let body: Value = if is_sse {
        let text = std::str::from_utf8(&raw).unwrap();
        let data_line = text
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .next_back()
            .expect("SSE response must contain a JSON-RPC data frame");
        serde_json::from_str(data_line).unwrap()
    } else {
        serde_json::from_slice(&raw).unwrap()
    };
    assert!(body.get("error").is_none(), "MCP error: {body}");
    body["result"].clone()
}

pub async fn mcp_call(app: &axum::Router, token: &str, tool: &str, args: Value) -> Value {
    mcp_rpc(
        app,
        token,
        "tools/call",
        json!({ "name": tool, "arguments": args }),
    )
    .await
}

/// Smooth, seeded prices for any ticker, so money assertions need no fixtures.
pub struct SyntheticMarket;

fn deterministic_series(ticker: &str, dates: &[NaiveDate]) -> Vec<f64> {
    let seed: u64 = ticker.bytes().fold(1469598103934665603u64, |acc, b| {
        acc.wrapping_mul(1099511628211) ^ (b as u64)
    });
    let beta_mkt = match ticker {
        "SPY" | "VTI" => 1.0,
        "NVDA" | "QQQ" | "XLK" | "SMH" => 1.45,
        "MSFT" => 1.15,
        "TLT" | "SHY" => -0.25,
        "GLD" => 0.10,
        "^VIX" | "VIX" => -2.2,
        "^TNX" | "TNX" => 0.35,
        _ => 0.65 + ((seed % 70) as f64) / 100.0,
    };
    let phase = ((seed % 360) as f64).to_radians();
    let freq = 0.13 + ((seed % 19) as f64) * 0.017;
    let base_price = if ticker.contains("TNX") {
        4.2
    } else if ticker.contains("VIX") {
        17.5
    } else if ticker.contains("USDJPY") {
        152.0
    } else {
        100.0 + (seed % 150) as f64
    };
    let mut price = base_price;
    let mut out = Vec::with_capacity(dates.len());
    for (i, _) in dates.iter().enumerate() {
        let t = i as f64;
        let mkt_r = 0.0018 + 0.018 * (0.29 * t).sin() + 0.011 * (0.67 * t + 0.4).cos();
        let idio_r = 0.009 * (freq * t + phase).sin() + 0.006 * (freq * 1.7 * t - phase).cos();
        if ticker.contains("TNX") {
            price = (price + (0.04 * mkt_r + 0.05 * idio_r) * 10.0).clamp(1.0, 9.0);
        } else {
            let r = (beta_mkt * mkt_r + idio_r).clamp(-0.18, 0.22);
            price = (price * (1.0 + r)).max(1.0);
        }
        out.push(price);
    }
    out
}

#[async_trait]
impl MarketDataProvider for SyntheticMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let n_weeks = lookback_weeks.unwrap_or(156).max(80);
        let end_d = end.unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
        let start_d = start.unwrap_or_else(|| end_d - ChronoDuration::weeks(n_weeks as i64));
        let mut dates = Vec::with_capacity(n_weeks + 2);
        let mut cur = start_d;
        while cur < end_d {
            dates.push(cur);
            cur += ChronoDuration::weeks(1);
        }
        let cols: Vec<Vec<f64>> = tickers
            .iter()
            .map(|t| deterministic_series(t, &dates))
            .collect();
        let mut rows = Vec::with_capacity(dates.len());
        for r in 0..dates.len() {
            rows.push(cols.iter().map(|c| c[r]).collect());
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
        let n_days = lookback_days.unwrap_or(30).max(10);
        let end_d = end.unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 12, 12).unwrap());
        let start_d = start.unwrap_or_else(|| end_d - ChronoDuration::days(n_days as i64));
        let mut dates = Vec::new();
        let mut cur = start_d;
        while cur < end_d {
            dates.push(cur);
            cur += ChronoDuration::days(1);
        }
        let cols: Vec<Vec<f64>> = tickers
            .iter()
            .map(|t| deterministic_series(t, &dates))
            .collect();
        let mut rows = Vec::with_capacity(dates.len());
        for r in 0..dates.len() {
            rows.push(cols.iter().map(|c| c[r]).collect());
        }
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }
}
