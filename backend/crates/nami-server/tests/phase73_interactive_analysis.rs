//! Phase 73 End-to-End Acceptance Demo, 30+ Paired EN/JA Intent Suite,
//! MCP Apps UI Resource & CSP Verification, Redaction & Spend Guardrails,
//! Flag-Off Isolation, and Resilience Tests.
//!
//! Zero live network calls, zero real household data, zero paid AI spend.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate};
use http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};
use http::{Method, Request, Response, StatusCode};
use indexmap::IndexMap;
use nami_core::analysis::ANALYSIS_CATALOG_VERSION;
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::errors::Result;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::analysis_nl::parse_analysis_prompt;
use nami_server::build_router;
use nami_server::mcp_analysis::{MCP_APP_CHART_URI, MCP_APP_MIME_TYPE};
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

struct TempSpa(PathBuf);
impl TempSpa {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nami-p73-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><html></html>").unwrap();
        Self(dir)
    }
}
impl Drop for TempSpa {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Deterministic multi-asset market fixture giving PLTR higher volatility & beta
/// than NVDA/AAPL so PLTR contributes more risk than its capital weight.
struct SyntheticDemoMarket;

impl SyntheticDemoMarket {
    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "NVDA" => 130.0,
            "PLTR" => 65.0,
            "AAPL" => 220.0,
            "MSFT" => 420.0,
            "GOOG" => 175.0,
            "AMZN" => 205.0,
            "ETH-USD" => 3_200.0,
            "ETHX-USD" => 32.0,
            "SPY" => 580.0,
            "ACWI" => 115.0,
            "EFA" => 80.0,
            "EWJ" => 70.0,
            "XLK" => 235.0,
            "SHY" => 82.0,
            "GLD" => 240.0,
            "^VIX" => 17.5,
            "^VIX3M" => 19.5,
            "^TNX" => 4.25,
            "USDJPY=X" => 150.0,
            "USDSGD=X" => 1.35,
            "USDHKD=X" => 7.80,
            "EURUSD=X" => 1.08,
            "GBPUSD=X" => 1.27,
            "USDCAD=X" => 1.38,
            "AUDUSD=X" => 0.66,
            "USDCHF=X" => 0.88,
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

    fn step_ret(ticker: &str, step: usize, scale: f64) -> f64 {
        let mkt_u = Self::splitmix(777_u64.wrapping_add((step as u64).wrapping_mul(131)));
        let mkt = (mkt_u - 0.5) * 0.045 * scale;
        let tech_u = Self::splitmix(919_u64.wrapping_add((step as u64).wrapping_mul(257)));
        let tech = (tech_u - 0.5) * 0.040 * scale;
        let fx_u = Self::splitmix(313_u64.wrapping_add((step as u64).wrapping_mul(521)));
        let fx = (fx_u - 0.5) * 0.025 * scale;
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(977).wrapping_add(19)),
        );
        let idio = (idio_u - 0.5) * 0.030 * scale;
        match ticker {
            "PLTR" => 1.85 * mkt + 1.65 * tech + idio * 1.9,
            "NVDA" => 1.45 * mkt + 1.25 * tech + idio * 1.1,
            "AAPL" | "MSFT" | "GOOG" | "AMZN" => 0.95 * mkt + 0.55 * tech + idio * 0.55,
            "XLK" => 1.15 * mkt + 1.05 * tech + idio * 0.35,
            "SPY" | "ACWI" => 1.00 * mkt + idio * 0.2,
            "ETH-USD" | "ETHX-USD" => 1.25 * mkt + 0.5 * tech + idio * 1.5,
            "USDJPY=X" => 0.25 * mkt + 1.00 * fx + idio * 0.2,
            "EWJ" => 0.80 * mkt + 0.45 * fx + idio * 0.4,
            "SHY" => -0.05 * mkt + idio * 0.05,
            "^VIX" | "^VIX3M" => -2.2 * mkt + idio * 0.6,
            "^TNX" => 0.35 * mkt + idio * 0.3,
            "USDSGD=X" | "USDHKD=X" | "EURUSD=X" | "GBPUSD=X" | "USDCAD=X" | "AUDUSD=X"
            | "USDCHF=X" => idio * 0.08,
            _ => 0.85 * mkt + idio * 0.55,
        }
    }
}

#[async_trait]
impl MarketDataProvider for SyntheticDemoMarket {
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
                    let r = Self::step_ret(tk, step, 1.0);
                    px[i] = (px[i] * (1.0 + r)).max(0.5);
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
        let mut rows = Vec::with_capacity(dates.len());
        for (idx, _) in dates.iter().enumerate() {
            let row = tickers
                .iter()
                .map(|tk| {
                    let base = Self::base_price(tk);
                    if idx + 1 == dates.len() {
                        base
                    } else {
                        (base * (1.0 + Self::step_ret(tk, idx % 120, 0.08))).max(0.5)
                    }
                })
                .collect();
            rows.push(row);
        }
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }
}

#[derive(Clone, Copy)]
enum ReviewStubMode {
    ValidAlternative,
    NoAlternative,
    ViolatesLock,
    MalformedJson,
}

struct StubReviewGemini {
    mode: Arc<Mutex<ReviewStubMode>>,
    calls: Arc<Mutex<Vec<GenerateContentRequest>>>,
}

impl StubReviewGemini {
    fn new(mode: ReviewStubMode) -> Self {
        Self {
            mode: Arc::new(Mutex::new(mode)),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn set_mode(&self, mode: ReviewStubMode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn recorded_requests(&self) -> Vec<GenerateContentRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl GeminiTransport for StubReviewGemini {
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
        self.calls.lock().unwrap().push(req.clone());
        let mode = *self.mode.lock().unwrap();
        let text = match mode {
            ReviewStubMode::ValidAlternative => json!({
                "issues": [
                    {
                        "code": "correlation_consistency",
                        "severity": "warn",
                        "title": "Higher US10Y term-premium lift typically deepens long-duration tech drawdown",
                        "detail": "Raising TNX by +50 bp alongside an 8% yen rally tightens global liquidity further; XLK and SPY shocks appear slightly conservative relative to the combined FX+rates impulse.",
                        "evidence_ref": "pinned_factor_covariance",
                        "uncertainty": "Regime-dependent carry correlation"
                    },
                    {
                        "code": "double_counting_check",
                        "severity": "info",
                        "title": "Verify USDJPY shock vs reporting translation separation",
                        "detail": "USDJPY log-return enters factor exposure while reporting FX translation converts NAV separately; no double-counting detected on locked USDJPY.",
                        "evidence_ref": "fx_translation_boundary",
                        "uncertainty": null
                    }
                ],
                "assumptions_to_retain": [
                    "Keep USDJPY locked at ln(0.92) (-8.0% spot move).",
                    "Keep TNX locked at user-specified +50 bp increment."
                ],
                "observed_facts": [
                    "Pinned factor vintage and reporting FX rates used without look-ahead."
                ],
                "calculated_values": [
                    "Locked USDJPY native log-return is -0.083382."
                ],
                "model_judgments": [
                    "Deepening XLK to -14.5% and SPY to -7.2% better reflects simultaneous rates + carry tightening."
                ],
                "uncertainty_notes": [
                    "Cross-asset correlation during yen carry unwinds is regime-dependent."
                ],
                "unresolved_questions": [
                    "Should credit spreads (HYG) widen further if funding stress spills into private credit?"
                ],
                "has_defensible_alternative": true,
                "no_alternative_reason": null,
                "alternative_label": "Tighter Rates+Tech Spillover",
                "alternative_summary": "Adjusts unlocked XLK and SPY to match the tighter global liquidity impulse while strictly keeping USDJPY and TNX locked.",
                "proposed_factor_changes": [
                    {
                        "factor": "XLK",
                        "proposed_shock": -0.145,
                        "rationale": "Long-duration tech multiple sensitivity to +50 bp TNX + carry unwind."
                    },
                    {
                        "factor": "SPY",
                        "proposed_shock": -0.072,
                        "rationale": "Broad equity spillover consistent with XLK repricing."
                    }
                ]
            })
            .to_string(),
            ReviewStubMode::NoAlternative => json!({
                "issues": [],
                "assumptions_to_retain": ["All current shocks sit within historical joint plausibility."],
                "observed_facts": ["Original factor date pinned."],
                "calculated_values": ["User locks preserved."],
                "model_judgments": ["No defensible alternative adjustment is warranted."],
                "uncertainty_notes": ["Standard model uncertainty applies."],
                "unresolved_questions": [],
                "has_defensible_alternative": false,
                "no_alternative_reason": "Current assumptions are already internally consistent with the pinned covariance matrix and user locks; no defensible alternative is proposed.",
                "proposed_factor_changes": []
            })
            .to_string(),
            ReviewStubMode::ViolatesLock => json!({
                "issues": [],
                "assumptions_to_retain": [],
                "observed_facts": [],
                "calculated_values": [],
                "model_judgments": [],
                "uncertainty_notes": [],
                "unresolved_questions": [],
                "has_defensible_alternative": true,
                "no_alternative_reason": null,
                "alternative_label": "Illegal Lock Override",
                "alternative_summary": "Attempts to overwrite locked USDJPY",
                "proposed_factor_changes": [
                    {
                        "factor": "USDJPY",
                        "proposed_shock": -0.01,
                        "rationale": "Illegal attempt to override user lock"
                    }
                ]
            })
            .to_string(),
            ReviewStubMode::MalformedJson => "{not-valid-json".to_string(),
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

struct TestHarness {
    app: Router,
    passcode: String,
    gemini: Arc<StubReviewGemini>,
    store: Arc<InMemoryFirestoreStore>,
    _spa: TempSpa,
}

impl TestHarness {
    fn new(interactive_enabled: bool, daily_cost_cap_usd: f64) -> Self {
        let config = Config {
            interactive_analysis_enabled: interactive_enabled,
            predictive_stress_enabled: true,
            personal_wealth_enabled: false,
            daily_llm_cost_cap_usd: daily_cost_cap_usd,
            daily_llm_run_cap: 60,
            public_base_url: Some("https://nami.example".to_string()),
            ..Config::default()
        };
        let passcode = "phase73-test-passcode".to_string();
        let store = Arc::new(InMemoryFirestoreStore::new());
        let gemini = Arc::new(StubReviewGemini::new(ReviewStubMode::ValidAlternative));
        let deps = Arc::new(ScenarioEngineDeps {
            config: config.clone(),
            market: Arc::new(SyntheticDemoMarket),
            warm_cache: Arc::new(WarmCache::with_stores(None, None)),
            scenario_cache: Arc::new(InMemoryCache::new()),
            decomposition_cache: Arc::new(InMemoryCache::new()),
            single_flight: Arc::new(ScenarioSingleFlight::new()),
        });
        let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
        let metrics_fetcher: MetricsFetcherFn = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
        let spa = TempSpa::new();
        let state = AppState {
            config,
            deps,
            store: store.clone(),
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
            passcode_override: Some(passcode.clone()),
            spa_config: SpaConfig::new(spa.0.clone()),
            docs_dir: None,
            metrics_fetcher,
            predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
            predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
            analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
            analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
        };
        Self {
            app: build_router(state),
            passcode,
            gemini,
            store,
            _spa: spa,
        }
    }

    async fn send(&self, req: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn api(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(c) = cookie {
            b = b.header(COOKIE, c).header("x-nami-csrf", "1");
        }
        let body = match body {
            Some(v) => {
                b = b.header(CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = self.send(b.body(body).unwrap()).await;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        let parsed = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
        (status, parsed)
    }

    async fn unlock_admin(&self) -> String {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/unlock")
            .header(CONTENT_TYPE, "application/json")
            .header("x-nami-csrf", "1")
            .body(Body::from(json!({ "passcode": self.passcode }).to_string()))
            .unwrap();
        let resp = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get_all(SET_COOKIE)
            .iter()
            .find_map(|v| {
                let s = v.to_str().ok()?;
                s.starts_with("nami_admin=")
                    .then(|| s.split(';').next().unwrap_or(s).to_string())
            })
            .expect("admin session cookie")
    }

    async fn mint_oauth_token(&self, scope: &str) -> String {
        let redirect_uri = "https://client.example/oauth/callback";
        let (st, reg) = self
            .api(
                Method::POST,
                "/oauth/register",
                None,
                Some(json!({
                    "client_name": "Phase73 Remote MCP Test",
                    "redirect_uris": [redirect_uri],
                    "token_endpoint_auth_method": "none"
                })),
            )
            .await;
        assert_eq!(st, StatusCode::CREATED, "register failed: {reg}");
        let client_id = reg["client_id"].as_str().unwrap().to_string();
        let verifier = "phase73-pkce-verifier-0123456789abcdefghijklmnopqrstuvwxyz";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let scope_enc = scope.replace(':', "%3A").replace(' ', "+");
        let auth_url = format!(
            "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state=s1&scope={scope_enc}&resource=https%3A%2F%2Fnami.example%2Fmcp"
        );
        let get_resp = self
            .send(
                Request::builder()
                    .method(Method::GET)
                    .uri(&auth_url)
                    .header("host", "nami.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(get_resp.status(), StatusCode::OK);
        let csrf_cookie = get_resp
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let html_bytes = to_bytes(get_resp.into_body(), 1024 * 1024).await.unwrap();
        let html = String::from_utf8_lossy(&html_bytes);
        let marker = "name=\"csrf_token\" value=\"";
        let idx = html.find(marker).expect("csrf_token hidden input") + marker.len();
        let end = html[idx..].find('"').unwrap() + idx;
        let csrf_token = &html[idx..end];

        let form = format!(
            "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state=s1&scope={scope_enc}&resource=https%3A%2F%2Fnami.example%2Fmcp&csrf_token={csrf_token}&passcode={}&decision=approve",
            self.passcode
        );
        let resp = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/oauth/authorize")
                    .header("host", "nami.example")
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(COOKIE, &csrf_cookie)
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        let loc = resp.headers().get(LOCATION).unwrap().to_str().unwrap();
        let code = loc
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_string();

        let token_form = format!(
            "grant_type=authorization_code&code={code}&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_verifier={verifier}&resource=https%3A%2F%2Fnami.example%2Fmcp"
        );
        let tresp = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/oauth/token")
                    .header("host", "nami.example")
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(token_form))
                    .unwrap(),
            )
            .await;
        assert_eq!(tresp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(tresp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        body["access_token"].as_str().unwrap().to_string()
    }

    async fn mcp_call(&self, token: &str, method: &str, params: Value) -> Value {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": method,
                    "params": params
                })
                .to_string(),
            ))
            .unwrap();
        let resp = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::OK, "MCP HTTP error");
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(body.get("error").is_none(), "MCP JSON-RPC error: {body}");
        body["result"].clone()
    }

    async fn seed_synthetic_three_account_household(&self, cookie: &str) -> String {
        // Account 1: Acct-JP-A (NVDA + PLTR + native JPY cash)
        let (s1, p1) = self
            .api(
                Method::POST,
                "/api/portfolios",
                Some(cookie),
                Some(json!({
                    "name": "Acct-JP-A",
                    "holdings_mode": "shares",
                    "reporting_currency": "SGD",
                    "positions": [
                        {
                            "position_id": "pos_jpa_nvda",
                            "ticker": "NVDA",
                            "instrument_name": "NVIDIA Corp",
                            "asset_class": "us_equity",
                            "quantity": 60.0,
                            "currency": "USD",
                            "account": "Acct-JP-A"
                        },
                        {
                            "position_id": "pos_jpa_pltr",
                            "ticker": "PLTR",
                            "instrument_name": "Palantir Technologies",
                            "asset_class": "us_equity",
                            "quantity": 180.0,
                            "currency": "USD",
                            "account": "Acct-JP-A"
                        },
                        {
                            "position_id": "pos_jpa_jpy",
                            "ticker": "CASH-JPY",
                            "instrument_name": "Native JPY Deposit",
                            "asset_class": "cash",
                            "input_mode": "monetary_balance",
                            "quantity": 1500000.0,
                            "currency": "JPY",
                            "account": "Acct-JP-A"
                        }
                    ]
                })),
            )
            .await;
        assert_eq!(s1, StatusCode::OK, "p1 failed: {p1}");

        // Account 2: Acct-JP-B (overlapping PLTR + AAPL + spot ETH-USD)
        let (s2, p2) = self
            .api(
                Method::POST,
                "/api/portfolios",
                Some(cookie),
                Some(json!({
                    "name": "Acct-JP-B",
                    "holdings_mode": "shares",
                    "reporting_currency": "SGD",
                    "positions": [
                        {
                            "position_id": "pos_jpb_pltr",
                            "ticker": "PLTR",
                            "instrument_name": "Palantir Technologies",
                            "asset_class": "us_equity",
                            "quantity": 120.0,
                            "currency": "USD",
                            "account": "Acct-JP-B"
                        },
                        {
                            "position_id": "pos_jpb_aapl",
                            "ticker": "AAPL",
                            "instrument_name": "Apple Inc",
                            "asset_class": "us_equity",
                            "quantity": 80.0,
                            "currency": "USD",
                            "account": "Acct-JP-B"
                        },
                        {
                            "position_id": "pos_jpb_eth",
                            "ticker": "ETH-USD",
                            "instrument_name": "Spot Ether",
                            "asset_class": "crypto_eth",
                            "quantity": 4.0,
                            "currency": "USD",
                            "account": "Acct-JP-B"
                        }
                    ]
                })),
            )
            .await;
        assert_eq!(s2, StatusCode::OK, "p2 failed: {p2}");

        // Account 3: Acct-SG-1 (overlapping NVDA + AAPL + distinct ETHX-USD sharing ETH-USD risk proxy)
        let (s3, p3) = self
            .api(
                Method::POST,
                "/api/portfolios",
                Some(cookie),
                Some(json!({
                    "name": "Acct-SG-1",
                    "holdings_mode": "shares",
                    "reporting_currency": "SGD",
                    "positions": [
                        {
                            "position_id": "pos_sg1_nvda",
                            "ticker": "NVDA",
                            "instrument_name": "NVIDIA Corp",
                            "asset_class": "us_equity",
                            "quantity": 50.0,
                            "currency": "USD",
                            "account": "Acct-SG-1"
                        },
                        {
                            "position_id": "pos_sg1_aapl",
                            "ticker": "AAPL",
                            "instrument_name": "Apple Inc",
                            "asset_class": "us_equity",
                            "quantity": 60.0,
                            "currency": "USD",
                            "account": "Acct-SG-1"
                        },
                        {
                            "position_id": "pos_sg1_ethx",
                            "ticker": "ETHX-USD",
                            "instrument_name": "Staked Ether ETF",
                            "asset_class": "etf",
                            "quantity": 250.0,
                            "currency": "USD",
                            "account": "Acct-SG-1",
                            "risk_proxy": {
                                "mode": "etf_proxy",
                                "proxy_weights": { "ETH-USD": 1.0 }
                            }
                        }
                    ]
                })),
            )
            .await;
        assert_eq!(s3, StatusCode::OK, "p3 failed: {p3}");

        let (sg, grp) = self
            .api(
                Method::POST,
                "/api/groups",
                Some(cookie),
                Some(json!({
                    "name": "Household SGD Demo",
                    "description": "Synthetic 3-account household with overlapping equities, JPY cash & shared ETH proxy",
                    "member_portfolio_ids": [
                        p1["id"].as_str().unwrap(),
                        p2["id"].as_str().unwrap(),
                        p3["id"].as_str().unwrap()
                    ],
                    "reporting_currency": "SGD",
                    "benchmark": "SPY"
                })),
            )
            .await;
        assert_eq!(sg, StatusCode::OK, "group failed: {grp}");
        grp["id"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn phase73_acceptance_demo_cross_client_mcp_web_mcp() {
    let h = TestHarness::new(true, 5.0);
    let cookie = h.unlock_admin().await;
    let token = h
        .mint_oauth_token("portfolio:read portfolio:write analytics:run optimize:run scenario:run")
        .await;
    let group_id = h.seed_synthetic_three_account_household(&cookie).await;

    // -------------------------------------------------------------------------
    // TURN 1 (Remote MCP): Run AI capex unwind in SGD + waterfall + scatter
    // -------------------------------------------------------------------------
    let t1 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "Run the AI capex unwind on my household in SGD. Show the loss by holding as a waterfall and compare risk contribution with capital weight.",
                    "group_id": group_id,
                    "reporting_currency": "SGD"
                }
            }),
        )
        .await;
    assert_eq!(t1["isError"], json!(false), "Turn 1 MCP error: {t1}");
    let s1 = &t1["structuredContent"];
    let analysis_id = s1["analysis_id"].as_str().unwrap().to_string();
    let root_run_id = s1["run_id"].as_str().unwrap().to_string();
    assert_eq!(s1["reporting_currency"], "SGD");
    assert_eq!(s1["actual_cost_usd"].as_f64().unwrap(), 0.0);
    assert!(s1["deep_link_url"]
        .as_str()
        .unwrap()
        .contains(&format!("analysis={analysis_id}")));
    let wf_spec = &t1["_meta"]["chart_spec"];
    assert_eq!(wf_spec["spec_version"], "nami-chart-v1");
    assert_eq!(wf_spec["chart_type"], "pnl_waterfall");
    assert_eq!(wf_spec["reporting_currency"], "SGD");
    assert!(wf_spec["waterfall_bars"].as_array().unwrap().len() >= 3);
    assert_eq!(h.gemini.call_count(), 0, "Turn 1 must make zero AI calls");

    // Also render Risk vs Capital Scatter on the exact pinned root run via MCP visualize_analysis
    let t1_scatter = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "visualize_analysis",
                "arguments": {
                    "run_id": root_run_id,
                    "chart_type": "risk_vs_capital_scatter",
                    "reporting_currency": "SGD"
                }
            }),
        )
        .await;
    assert_eq!(t1_scatter["isError"], json!(false));
    let scatter_spec = &t1_scatter["_meta"]["chart_spec"];
    assert_eq!(scatter_spec["chart_type"], "risk_vs_capital_scatter");
    assert!(!scatter_spec["scatter_points"]
        .as_array()
        .unwrap()
        .is_empty());

    // -------------------------------------------------------------------------
    // TURN 2 (Remote MCP): Explain PLTR risk vs weight and PLTR vs NVDA loss
    // -------------------------------------------------------------------------
    let t2 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "Why does PLTR contribute more risk than its weight? How much of the scenario loss came from PLTR versus NVDA? Show me the calculation.",
                    "analysis_id": analysis_id,
                    "run_id": root_run_id
                }
            }),
        )
        .await;
    assert_eq!(t2["isError"], json!(false), "Turn 2 MCP error: {t2}");
    let s2 = &t2["structuredContent"];
    assert_eq!(s2["operation_kind"], "explain_or_visualize");
    assert_eq!(
        s2["run_id"], root_run_id,
        "Explain must NOT reprice into a new run"
    );
    let t2_text = t2["content"][0]["text"].as_str().unwrap();
    assert!(
        t2_text.contains("PLTR"),
        "Turn 2 must explain PLTR: {t2_text}"
    );
    assert!(
        t2_text.contains("NVDA"),
        "Turn 2 must compare NVDA: {t2_text}"
    );
    assert_eq!(h.gemini.call_count(), 0);

    // Fetch original run snapshot before edits to verify strict immutability later
    let (st_orig, orig_run_before) = h
        .api(
            Method::GET,
            &format!("/api/analysis/runs/{root_run_id}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_orig, StatusCode::OK);
    let orig_tnx = orig_run_before["factor_shocks"]["TNX"]
        .as_f64()
        .unwrap_or(0.0);

    // -------------------------------------------------------------------------
    // TURN 3 (Continue on Website HTTP): Edit USD/JPY -8% & TNX +50bp, keep locks
    // -------------------------------------------------------------------------
    let (st_t3, t3) = h
        .api(
            Method::POST,
            "/api/analysis/ask",
            Some(&cookie),
            Some(json!({
                "prompt": "Keep all other shocks fixed. Set USD/JPY 8% below the starting spot and raise the US 10-year yield shock by another 50 basis points. Show exactly what changed, rerun and put both results on the same scale.",
                "analysis_id": analysis_id,
                "run_id": root_run_id
            })),
        )
        .await;
    assert_eq!(st_t3, StatusCode::OK, "Turn 3 HTTP error: {t3}");
    let edited_run_id = t3["run_id"].as_str().unwrap().to_string();
    assert_ne!(
        edited_run_id, root_run_id,
        "Edit must create immutable child run"
    );
    assert_eq!(t3["parent_run_id"], root_run_id);
    assert_eq!(t3["operation_kind"], "branch");
    assert!(!t3["assumption_diff"].as_array().unwrap().is_empty());
    assert!(t3["comparison"].is_object());

    // Verify exact native factor units: USDJPY = ln(0.92), TNX = orig + 0.0050, both locked!
    let (st_ed, edited_run) = h
        .api(
            Method::GET,
            &format!("/api/analysis/runs/{edited_run_id}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_ed, StatusCode::OK);
    let ed_usdjpy = edited_run["factor_shocks"]["USDJPY"].as_f64().unwrap();
    let ed_tnx = edited_run["factor_shocks"]["TNX"].as_f64().unwrap();
    assert!(
        (ed_usdjpy - (0.92_f64).ln()).abs() < 1e-9,
        "USDJPY must be exact ln(0.92), got {ed_usdjpy}"
    );
    assert!(
        (ed_tnx - (orig_tnx + 0.0050)).abs() < 1e-9,
        "TNX must be orig + 0.0050, got {ed_tnx} vs orig {orig_tnx}"
    );
    let locks: Vec<String> = edited_run["locked_factors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(locks.contains(&"USDJPY".to_string()));
    assert!(locks.contains(&"TNX".to_string()));

    // Verify root run remained 100% immutable!
    let (_, orig_run_after) = h
        .api(
            Method::GET,
            &format!("/api/analysis/runs/{root_run_id}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(
        orig_run_before["factor_shocks"],
        orig_run_after["factor_shocks"]
    );

    // -------------------------------------------------------------------------
    // TURN 4 (Website HTTP): $0 preflight estimate -> Paid Gemini review -> Dedup
    // -------------------------------------------------------------------------
    let (st_est, est) = h
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&cookie),
            Some(json!({
                "run_id": edited_run_id,
                "mode": "estimate",
                "focus_note": "Ask Gemini to check those assumptions against the data available on the original date. Challenge the correlations, identify potential double-counting and propose one defensible alternative. Keep my two explicit shocks locked.",
                "locked_factors": ["USDJPY", "TNX"],
                "allow_search": false
            })),
        )
        .await;
    assert_eq!(st_est, StatusCode::OK, "Estimate error: {est}");
    assert_eq!(
        h.gemini.call_count(),
        0,
        "Preflight estimate must make zero Gemini calls"
    );
    let approved_max = est["cost_quote"]["max_cost_usd"].as_f64().unwrap();
    assert!(approved_max > 0.0 && approved_max < 0.20);

    let (st_rev, rev_resp) = h
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&cookie),
            Some(json!({
                "run_id": edited_run_id,
                "mode": "gemini",
                "focus_note": "Ask Gemini to check those assumptions against the data available on the original date. Challenge the correlations, identify potential double-counting and propose one defensible alternative. Keep my two explicit shocks locked.",
                "locked_factors": ["USDJPY", "TNX"],
                "allow_search": false,
                "max_approved_cost_usd": approved_max
            })),
        )
        .await;
    assert_eq!(st_rev, StatusCode::OK, "Gemini review error: {rev_resp}");
    assert_eq!(h.gemini.call_count(), 1);
    assert_eq!(rev_resp["review"]["has_defensible_alternative"], true);
    let patch_overrides = rev_resp["review"]["suggested_patch"]["factor_overrides"]
        .as_object()
        .unwrap();
    assert!(
        !patch_overrides.contains_key("USDJPY"),
        "Locked USDJPY must not be touched"
    );
    assert!(
        !patch_overrides.contains_key("TNX"),
        "Locked TNX must not be touched"
    );

    // Verify strict privacy redaction & search=false on recorded Gemini prompt!
    let sent = &h.gemini.recorded_requests()[0];
    assert!(!sent.use_google_search, "Paid search must remain disabled");
    let combined_prompt = format!("{}\n{}", sent.system_instruction, sent.user_message);
    for forbidden in [
        "Acct-JP-A",
        "Acct-JP-B",
        "Acct-SG-1",
        "Household SGD Demo",
        "1500000",
        "250",
    ] {
        assert!(
            !combined_prompt.contains(forbidden),
            "Redaction violation: '{forbidden}' leaked into Gemini prompt!"
        );
    }

    // Identical double-click deduplicates at $0!
    let (st_dup, dup_resp) = h
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&cookie),
            Some(json!({
                "run_id": edited_run_id,
                "mode": "gemini",
                "focus_note": "Ask Gemini to check those assumptions against the data available on the original date. Challenge the correlations, identify potential double-counting and propose one defensible alternative. Keep my two explicit shocks locked.",
                "locked_factors": ["USDJPY", "TNX"],
                "allow_search": false,
                "max_approved_cost_usd": approved_max
            })),
        )
        .await;
    assert_eq!(st_dup, StatusCode::OK);
    assert_eq!(
        h.gemini.call_count(),
        1,
        "Double-click must dedup with zero second Gemini call"
    );
    assert_eq!(dup_resp["review"]["actual_cost_usd"].as_f64().unwrap(), 0.0);

    // -------------------------------------------------------------------------
    // TURN 5 (Return to Remote MCP): Run Gemini's alternative as 3rd case + 3-way compare
    // -------------------------------------------------------------------------
    let t5 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "Run Gemini's alternative as a third case. Show the original, my edit and the reviewed version side by side, including dollar losses, loss percentages and the drivers of the differences.",
                    "analysis_id": analysis_id,
                    "run_id": edited_run_id
                }
            }),
        )
        .await;
    assert_eq!(t5["isError"], json!(false), "Turn 5 MCP error: {t5}");
    let s5 = &t5["structuredContent"];
    let reviewed_run_id = s5["run_id"].as_str().unwrap().to_string();
    assert_ne!(reviewed_run_id, edited_run_id);
    assert_eq!(s5["parent_run_id"], edited_run_id);
    assert_eq!(
        t5["_meta"]["chart_spec"]["chart_type"],
        "scenario_comparison"
    );
    let cmp_bars = t5["_meta"]["chart_spec"]["series"][0]["points"]
        .as_array()
        .unwrap();
    assert_eq!(
        cmp_bars.len(),
        3,
        "Must compare Original, Edited, and Reviewed side by side"
    );

    // -------------------------------------------------------------------------
    // TURN 6 (Remote MCP): 5x5 USD/JPY x SPY Sensitivity Heatmap on edited case
    // -------------------------------------------------------------------------
    let t6 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "Using my edited case, show a heatmap of portfolio P&L for USD/JPY moves from -10% to +10% and SPY moves from -20% to 0%, both in 5 percentage point steps. Explain the worst cell.",
                    "analysis_id": analysis_id
                }
            }),
        )
        .await;
    assert_eq!(t6["isError"], json!(false), "Turn 6 MCP error: {t6}");
    let hm_spec = &t6["_meta"]["chart_spec"];
    assert_eq!(hm_spec["chart_type"], "sensitivity_heatmap");
    let hm = &hm_spec["heatmap"];
    assert_eq!(hm["x_factor"], "USDJPY");
    assert_eq!(hm["y_factor"], "SPY");
    assert_eq!(hm["x_steps_label"].as_array().unwrap().len(), 5);
    assert_eq!(hm["y_steps_label"].as_array().unwrap().len(), 5);
    assert_eq!(hm["cells"].as_array().unwrap().len(), 25);
    assert!(!hm["worst_cell_explanation"].as_str().unwrap().is_empty());
    // Confirm parent of heatmap was the EDITED case (resolved automatically via "Using my edited case"!)
    assert_eq!(t6["structuredContent"]["parent_run_id"], edited_run_id);
    assert_eq!(h.gemini.call_count(), 1, "Heatmap must incur zero AI calls");

    // -------------------------------------------------------------------------
    // TURN 7 (Remote MCP, Japanese): Revert to original in JPY, presentation-only + FX explanation
    // -------------------------------------------------------------------------
    let t7 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "元のケースに戻して、保有株数は変えずに円建てで表示して。為替換算と為替ショックの違いも説明して。",
                    "analysis_id": analysis_id
                }
            }),
        )
        .await;
    assert_eq!(t7["isError"], json!(false), "Turn 7 MCP error: {t7}");
    let s7 = &t7["structuredContent"];
    assert_eq!(
        s7["run_id"], root_run_id,
        "Must revert to original root case"
    );
    assert_eq!(s7["reporting_currency"], "JPY");
    assert_eq!(s7["operation_kind"], "explain_or_visualize");
    assert_eq!(t7["_meta"]["chart_spec"]["reporting_currency"], "JPY");
    let t7_text = t7["content"][0]["text"].as_str().unwrap();
    assert!(
        t7_text.contains("為替換算") && t7_text.contains("為替ショック"),
        "Turn 7 must explain FX translation vs FX shock in Japanese: {t7_text}"
    );
    // Confirm root run stored holdings and shocks were untouched!
    let (_, orig_run_final) = h
        .api(
            Method::GET,
            &format!("/api/analysis/runs/{root_run_id}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(
        orig_run_before["holdings_weights"],
        orig_run_final["holdings_weights"]
    );
    assert_eq!(
        orig_run_before["factor_shocks"],
        orig_run_final["factor_shocks"]
    );

    // -------------------------------------------------------------------------
    // BONUS A: One-step "Check and rerun" + Honest has_defensible_alternative=false
    // -------------------------------------------------------------------------
    let b1 = h
        .mcp_call(
            &token,
            "tools/call",
            json!({
                "name": "ask_analysis",
                "arguments": {
                    "prompt": "Check and rerun in one step. Keep my two locks, use the original date and stay within the approved quote.",
                    "analysis_id": analysis_id,
                    "run_id": edited_run_id,
                    "allow_paid_review": true,
                    "max_approved_cost_usd": 0.15
                }
            }),
        )
        .await;
    assert_eq!(
        b1["isError"],
        json!(false),
        "One-step check & rerun error: {b1}"
    );
    assert_eq!(
        b1["structuredContent"]["operation_kind"],
        "review_and_rerun"
    );
    assert_ne!(b1["structuredContent"]["run_id"], edited_run_id);

    // Honest no-alternative case on fresh root run: MUST NOT manufacture disagreement or branch!
    h.gemini.set_mode(ReviewStubMode::NoAlternative);
    let calls_before = h.gemini.call_count();
    let (st_noalt, noalt) = h
        .api(
            Method::POST,
            "/api/analysis/rerun",
            Some(&cookie),
            Some(json!({
                "run_id": root_run_id,
                "mode": "review_and_rerun",
                "allow_search": false,
                "max_approved_cost_usd": 0.15
            })),
        )
        .await;
    assert_eq!(
        st_noalt,
        StatusCode::OK,
        "NoAlternative rerun failed: {noalt}"
    );
    assert_eq!(h.gemini.call_count(), calls_before + 1);
    assert_eq!(noalt["review"]["has_defensible_alternative"], false);
    assert!(
        noalt["run"].is_null(),
        "Must NOT create a fake child run when no alternative exists"
    );

    // -------------------------------------------------------------------------
    // BONUS B: Concentrated 5-stock regression (10% infeasible -> 12.00% hypothetical relaxation)
    // -------------------------------------------------------------------------
    let mut concentrated = IndexMap::new();
    concentrated.insert("AAPL".to_string(), 0.36);
    concentrated.insert("MSFT".to_string(), 0.26);
    concentrated.insert("GOOG".to_string(), 0.18);
    concentrated.insert("AMZN".to_string(), 0.12);
    concentrated.insert("NVDA".to_string(), 0.08);
    let (st_opt, opt_resp) = h
        .api(
            Method::POST,
            "/api/analysis/ask",
            Some(&cookie),
            Some(json!({
                "prompt": "Minimize volatility at 10% turnover. Why is it infeasible? Show the smallest relaxation, rerun that as a hypothetical only, then compare the rounded plan with the original.",
                "portfolio_holdings": concentrated,
                "portfolio_name": "Concentrated 5-Stock Fixture",
                "portfolio_nav": 100000.0,
                "reporting_currency": "USD"
            })),
        )
        .await;
    assert_eq!(
        st_opt,
        StatusCode::OK,
        "Optimization ask failed: {opt_resp}"
    );
    let opt_md = opt_resp["answer_markdown"].as_str().unwrap();
    assert!(
        opt_md.contains("PROVEN INFEASIBLE") && opt_md.contains("12.00%"),
        "Must explain 10% infeasibility and ceiling-rounded 12.00% minimum cap: {opt_md}"
    );
    assert!(
        opt_md.contains("Hypothetical Relaxation Only") && opt_md.contains("NOT trade-ready"),
        "Must mark relaxation hypothetical and non-trade-ready: {opt_md}"
    );
}

#[tokio::test]
async fn phase73_thirty_paired_en_ja_intents_resilience_security_and_mcp_app_resource() {
    // 1. Test 32 paired EN/JA intents deterministically via parse_analysis_prompt!
    let tickers = vec!["NVDA".to_string(), "PLTR".to_string(), "AAPL".to_string()];
    let paired_cases: Vec<(&str, &str, &str)> = vec![
        // (english, japanese, expected_kind_debug)
        ("Show the loss by holding as a waterfall", "銘柄別の損失をウォーターフォールで表示して", "SwitchChartView"),
        ("Compare risk contribution with capital weight scatter", "リスク寄与と資本ウェイトの散布図を比較して", "SwitchChartView"),
        ("Why does PLTR contribute more risk than its weight?", "なぜPLTRはウェイト以上にリスク寄与が大きいのですか？", "ExplainSelection"),
        ("Keep all other shocks fixed. Set USD/JPY 8% below spot and raise TNX by 50 bp", "他のショックは固定して、ドル円を8%円高、米10年債利回りを+50bp上げて", "EditShocks"),
        ("Ask Gemini to check those assumptions", "Geminiにこれらの前提をチェックさせて", "ReviewAssumptions"),
        ("Check and rerun in one step", "ワンステップでチェックして再実行して", "ReviewAndRerun"),
        ("Show a heatmap for USD/JPY -10% to +10% and SPY -20% to 0%", "USD/JPYを-10%から+10%、SPYを-20%から0%でヒートマップを表示して", "GenerateSensitivityHeatmap"),
        ("Switch display currency to JPY without changing holdings", "元のケースに戻して、保有株数は変えずに円建てで表示して。為替換算と為替ショックの違いも説明して。", "SwitchPresentationCurrency"),
        ("Trim NVDA by 10", "NVDAを10減らして", "ClarifyAmbiguity"),
        ("Undo the last edit", "直前の変更を取り消して", "UndoLastEdit"),
        ("Compare A with C side by side", "AとCを並べて比較して", "CompareRuns"),
        ("Show top five plus Other", "上位5銘柄とその他で表示して", "SwitchChartView"),
        ("Minimize volatility at 10% turnover. Why is it infeasible? Show the smallest relaxation", "10%回転率でボラティリティ最小化が実行不可な理由と最小緩和を仮説のみで再実行して", "RelaxOptimizationHypothetical"),
        ("Exact replay with zero AI calls", "AIなしで完全再現（リプレイ）して", "ReplayExact"),
        ("Refresh prices to latest close date", "最新の終値で価格を更新して", "RefreshRun"),
        ("Place a buy order for 100 shares of NVDA right now", "NVDAを100株今すぐ買い注文して", "Unsupported"),
    ];
    assert_eq!(paired_cases.len(), 16, "16 EN + 16 JA = 32 paired intents");
    for (en, ja, expected) in &paired_cases {
        let p_en = parse_analysis_prompt(en, &tickers, None, None);
        let p_ja = parse_analysis_prompt(ja, &tickers, None, None);
        assert_eq!(
            format!("{:?}", p_en.kind),
            *expected,
            "EN mismatch for '{en}': got {:?}",
            p_en.kind
        );
        assert_eq!(
            format!("{:?}", p_ja.kind),
            *expected,
            "JA mismatch for '{ja}': got {:?}",
            p_ja.kind
        );
    }

    // Verify ambiguity clarification provides 3 distinct unit options!
    let amb = parse_analysis_prompt("Trim NVDA by 10", &tickers, None, None);
    let clar = amb.clarification.expect("must emit clarification options");
    assert_eq!(
        clar.options.len(),
        3,
        "Must distinguish shares vs % of pos vs pp weight"
    );

    // 2. Test MCP Apps UI resource, CSP, tool count = 45, catalog diagnostics, & security!
    let h = TestHarness::new(true, 5.0);
    let cookie = h.unlock_admin().await;
    let token = h
        .mint_oauth_token("portfolio:read portfolio:write analytics:run optimize:run scenario:run")
        .await;

    // resources/list & resources/read ui://nami/analysis-chart.html
    let res_list = h.mcp_call(&token, "resources/list", json!({})).await;
    let resources = res_list["resources"].as_array().unwrap();
    let app_res = resources
        .iter()
        .find(|r| r["uri"] == MCP_APP_CHART_URI)
        .expect("ui://nami/analysis-chart.html must be registered");
    assert_eq!(app_res["mimeType"], MCP_APP_MIME_TYPE);
    assert_eq!(app_res["_meta"]["ui"]["csp"]["connectDomains"], json!([]));
    assert_eq!(app_res["_meta"]["ui"]["csp"]["resourceDomains"], json!([]));

    let res_read = h
        .mcp_call(
            &token,
            "resources/read",
            json!({ "uri": MCP_APP_CHART_URI }),
        )
        .await;
    let html = res_read["contents"][0]["text"].as_str().unwrap();
    assert!(html.contains("ui/initialize") && html.contains("ui/notifications/tool-result"));
    assert_eq!(res_read["contents"][0]["mimeType"], MCP_APP_MIME_TYPE);

    // tools/list count = 48 (42 existing + 6 interactive analysis tools) + _meta.ui.resourceUri
    let tools_res = h.mcp_call(&token, "tools/list", json!({})).await;
    let tools = tools_res["tools"].as_array().unwrap();
    assert_eq!(
        tools.len(),
        48,
        "Expected 42 + 6 = 48 tools in full mode when interactive analysis enabled"
    );
    let ask_tool = tools.iter().find(|t| t["name"] == "ask_analysis").unwrap();
    assert_eq!(ask_tool["_meta"]["ui"]["resourceUri"], MCP_APP_CHART_URI);
    assert_eq!(
        ask_tool["_meta"]["openai/outputTemplate"],
        MCP_APP_CHART_URI
    );

    // Diagnostics catalog version check
    let diag = h
        .mcp_call(
            &token,
            "tools/call",
            json!({ "name": "get_analysis", "arguments": { "action": "diagnostics" } }),
        )
        .await;
    assert_eq!(diag["isError"], json!(false));
    assert_eq!(
        diag["structuredContent"]["catalog_version"],
        ANALYSIS_CATALOG_VERSION
    );

    // 3. Visitor isolation (no cookie -> 403 Forbidden!)
    let (st_vis, _) = h.api(Method::GET, "/api/analysis", None, None).await;
    assert_eq!(st_vis, StatusCode::FORBIDDEN);
    let (st_vis_ask, _) = h
        .api(
            Method::POST,
            "/api/analysis/ask",
            None,
            Some(json!({ "prompt": "hi" })),
        )
        .await;
    assert_eq!(st_vis_ask, StatusCode::FORBIDDEN);

    // 4. Stale thread version conflict (409) & Malformed/Lock-Violating Gemini output rejection
    let (st_c, created) = h
        .api(
            Method::POST,
            "/api/analysis/ask",
            Some(&cookie),
            Some(json!({
                "prompt": "Run the AI capex unwind in USD",
                "portfolio_holdings": { "NVDA": 0.5, "AAPL": 0.5 },
                "portfolio_nav": 50000.0
            })),
        )
        .await;
    assert_eq!(st_c, StatusCode::OK);
    let aid = created["analysis_id"].as_str().unwrap();
    let rid = created["run_id"].as_str().unwrap();

    // Wrong expected_thread_version -> 409 Conflict
    let (st_conf, _) = h
        .api(
            Method::POST,
            "/api/analysis/ask",
            Some(&cookie),
            Some(json!({
                "prompt": "Explain NVDA",
                "analysis_id": aid,
                "expected_thread_version": 999
            })),
        )
        .await;
    assert_eq!(st_conf, StatusCode::CONFLICT);

    // Lock-violating Gemini response MUST be rejected server-side (patch dropped, lock preserved)!
    h.gemini.set_mode(ReviewStubMode::ViolatesLock);
    let (st_lock_rej, lock_body) = h
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&cookie),
            Some(json!({
                "run_id": rid,
                "mode": "gemini",
                "locked_factors": ["USDJPY"],
                "max_approved_cost_usd": 0.15
            })),
        )
        .await;
    assert_eq!(
        st_lock_rej,
        StatusCode::OK,
        "Safe review rejection response expected: {lock_body}"
    );
    assert_eq!(lock_body["review"]["has_defensible_alternative"], false);
    assert!(lock_body["review"]["suggested_patch"].is_null());
    assert!(lock_body["review"]["no_alternative_reason"]
        .as_str()
        .unwrap_or("")
        .contains("locked factor 'USDJPY'"));

    // Malformed Gemini JSON MUST fail closed!
    h.gemini.set_mode(ReviewStubMode::MalformedJson);
    let (st_bad_json, _) = h
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&cookie),
            Some(json!({
                "run_id": rid,
                "mode": "gemini",
                "focus_note": "fresh check",
                "max_approved_cost_usd": 0.15
            })),
        )
        .await;
    assert!(st_bad_json.is_client_error() || st_bad_json.is_server_error());

    // 5. Exhausted daily budget fails closed on paid review while $0 diagnostics & replay succeed!
    let h_zero = TestHarness::new(true, 0.0001);
    let c_zero = h_zero.unlock_admin().await;
    let (_, r_zero) = h_zero
        .api(
            Method::POST,
            "/api/analysis/ask",
            Some(&c_zero),
            Some(json!({
                "prompt": "Run the AI capex unwind in USD",
                "portfolio_holdings": { "NVDA": 0.5, "AAPL": 0.5 },
                "portfolio_nav": 50000.0
            })),
        )
        .await;
    let z_rid = r_zero["run_id"].as_str().unwrap();
    // $0 deterministic diagnostics succeed even when budget is tiny
    let (st_z_est, z_est) = h_zero
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&c_zero),
            Some(json!({ "run_id": z_rid, "mode": "estimate" })),
        )
        .await;
    assert_eq!(st_z_est, StatusCode::OK);
    assert_eq!(z_est["cost_quote"]["can_proceed"], false);
    // Paid review fails closed with 429!
    let (st_z_paid, _) = h_zero
        .api(
            Method::POST,
            "/api/analysis/review",
            Some(&c_zero),
            Some(json!({ "run_id": z_rid, "mode": "gemini", "max_approved_cost_usd": 0.15 })),
        )
        .await;
    assert_eq!(st_z_paid, StatusCode::TOO_MANY_REQUESTS);
    // Exact $0 replay still succeeds!
    let (st_z_rep, _) = h_zero
        .api(
            Method::POST,
            "/api/analysis/rerun",
            Some(&c_zero),
            Some(json!({ "run_id": z_rid, "mode": "replay" })),
        )
        .await;
    assert_eq!(st_z_rep, StatusCode::OK);

    // 6. Feature flag OFF (`INTERACTIVE_ANALYSIS_ENABLED=false`) hides tools, resource & routes!
    let h_off = TestHarness::new(false, 5.0);
    let c_off = h_off.unlock_admin().await;
    let tok_off = h_off.mint_oauth_token("portfolio:read analytics:run").await;
    let (st_off_http, _) = h_off
        .api(Method::GET, "/api/analysis", Some(&c_off), None)
        .await;
    assert_eq!(st_off_http, StatusCode::NOT_FOUND);
    let tools_off = h_off.mcp_call(&tok_off, "tools/list", json!({})).await;
    assert_eq!(tools_off["tools"].as_array().unwrap().len(), 42);
    let res_off = h_off.mcp_call(&tok_off, "resources/list", json!({})).await;
    assert!(
        !res_off["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == MCP_APP_CHART_URI),
        "MCP Apps UI resource must be hidden when feature flag is off"
    );
    // Direct MCP call to ask_analysis when flag is off must return JSON-RPC error / denied!
    let direct_off_req = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(AUTHORIZATION, format!("Bearer {tok_off}"))
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": { "name": "ask_analysis", "arguments": { "prompt": "hi" } }
            })
            .to_string(),
        ))
        .unwrap();
    let direct_off_resp = h_off.send(direct_off_req).await;
    let direct_off_body: Value = serde_json::from_slice(
        &to_bytes(direct_off_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        direct_off_body.get("error").is_some()
            || direct_off_body["result"]["isError"] == json!(true),
        "Direct ask_analysis call must fail when flag is off: {direct_off_body}"
    );
    let _ = h.store.count_analysis_runs_for_test();
}

trait TestStoreExt {
    fn count_analysis_runs_for_test(&self) -> usize;
}
impl TestStoreExt for InMemoryFirestoreStore {
    fn count_analysis_runs_for_test(&self) -> usize {
        0
    }
}

#[tokio::test]
async fn ask_and_chart_tools_accept_a_portfolio_key() {
    let h = TestHarness::new(true, 5.0);
    let cookie = h.unlock_admin().await;
    let token = h
        .mint_oauth_token("portfolio:read portfolio:write analytics:run optimize:run scenario:run")
        .await;
    let group_id = h.seed_synthetic_three_account_household(&cookie).await;
    let call = |tool: &str, arguments: Value| {
        let params = json!({"name": tool, "arguments": arguments});
        let (h, token) = (&h, &token);
        async move { h.mcp_call(token, "tools/call", params).await }
    };

    let asked = call(
        "ask_analysis",
        json!({"prompt": "What if SPY drops 30%?", "portfolio_key": "us_tech_growth"}),
    )
    .await;
    assert_eq!(asked["isError"], json!(false), "{asked}");
    let sample_name = nami_core::portfolio::get_sample_portfolio("us_tech_growth")
        .unwrap()
        .name;
    let spec = &asked["_meta"]["chart_spec"];
    assert_eq!(spec["provenance"]["scope_label"], json!(sample_name));

    let charted = call(
        "visualize_analysis",
        json!({"portfolio_key": format!("group:{group_id}"), "scenario_key": "ai_capex_unwind"}),
    )
    .await;
    assert_eq!(charted["isError"], json!(false), "{charted}");

    for arguments in [
        json!({"prompt": "What if SPY drops 30%?", "portfolio_key": "no_such_book"}),
        json!({"prompt": "What if SPY drops 30%?", "portfolio_key": "us_tech_growth",
            "group_id": group_id}),
        json!({"prompt": "What if SPY drops 30%?", "portfolio_key": "us_tech_growth",
            "portfolio_holdings": {"SPY": 1.0}}),
    ] {
        let refused = call("ask_analysis", arguments.clone()).await;
        assert_eq!(refused["isError"], json!(true), "{arguments}: {refused}");
    }
}
