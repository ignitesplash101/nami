//! Machine-checked MCP tool/schema parity, household reconciliation, optimizer feasibility,
//! valuation basis RunManifest, and end-to-end HTTP <-> MCP numerical parity integration tests.
//!
//! Uses strictly fictional synthetic fixtures (Japan A, Japan B, Singapore, Wallet, Consolidated
//! Snapshot) and mocked market/LLM providers — zero live network calls and zero paid AI spend.

use std::collections::{BTreeSet, HashMap};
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
use nami_server::build_router;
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
        let dir = std::env::temp_dir().join(format!("nami-mcp-parity-{}", Uuid::new_v4()));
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

struct SyntheticMultiAssetMarket;

impl SyntheticMultiAssetMarket {
    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "NVDA" => 130.0,
            "AAPL" => 220.0,
            "7203.T" => 3_100.0,
            "6758.T" => 3_300.0,
            "D05.SI" => 40.0,
            "0700.HK" => 400.0,
            "ACWI" => 115.0,
            "SPY" => 580.0,
            "XLK" => 235.0,
            "SMH" => 250.0,
            "EWJ" => 70.0,
            "SHY" => 82.0,
            "TLT" => 92.0,
            "GLD" => 240.0,
            "BTC-USD" => 90_000.0,
            "ETH-USD" => 3_200.0,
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
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(977).wrapping_add(19)),
        );
        let idio = (idio_u - 0.5) * 0.032 * scale;
        match ticker {
            "SHY" => 0.0005 * scale + idio * 0.08,
            "TLT" => -0.25 * mkt + idio * 0.45,
            "GLD" => -0.15 * mkt + idio * 0.35,
            "USDJPY=X" => 0.20 * mkt + idio * 0.35,
            "USDSGD=X" | "USDHKD=X" | "EURUSD=X" | "GBPUSD=X" | "USDCAD=X" | "AUDUSD=X"
            | "USDCHF=X" => idio * 0.15,
            "^VIX" | "^VIX3M" => -2.2 * mkt + idio * 0.8,
            "^TNX" => 0.35 * mkt + idio * 0.4,
            "NVDA" | "SMH" => 1.55 * mkt + idio * 1.1,
            "XLK" => 1.25 * mkt + idio * 0.7,
            "BTC-USD" | "ETH-USD" => 1.15 * mkt + idio * 1.4,
            "7203.T" | "6758.T" | "EWJ" => 0.85 * mkt + idio * 0.75,
            "D05.SI" | "0700.HK" => 0.75 * mkt + idio * 0.7,
            _ => 0.95 * mkt + idio * 0.65,
        }
    }
}

#[async_trait]
impl MarketDataProvider for SyntheticMultiAssetMarket {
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
        let raw_end = end.unwrap_or_else(|| latest_market_date() + ChronoDuration::days(1));
        let last_day = raw_end - ChronoDuration::days(1);
        let days = lookback_days.unwrap_or(20).max(10);
        let start_d = start.unwrap_or(last_day - ChronoDuration::days(days as i64));
        let mut dates = Vec::new();
        let mut cur = start_d;
        while cur <= last_day {
            if cur.weekday().num_days_from_monday() < 5 {
                dates.push(cur);
            }
            cur += ChronoDuration::days(1);
        }
        if dates.is_empty() {
            dates.push(last_day);
        }
        // Anchor daily series on date offset from 1998-01-01 so BOTH historical crisis analog
        // windows (2000–2025) and explicit backdated `as_of_date` valuations produce distinct,
        // realistic non-zero point-in-time prices without look-ahead.
        let epoch = NaiveDate::from_ymd_opt(1998, 1, 1).unwrap();
        let last_recent = latest_market_date() - ChronoDuration::days(60);
        let is_historical_event_window = last_day < last_recent && dates.len() >= 2;
        let mut rows = Vec::with_capacity(dates.len());
        let n_dates = dates.len().max(1) as f64;
        for (idx, d) in dates.iter().enumerate() {
            let day_idx = (*d - epoch).num_days().max(0) as usize;
            let frac = if dates.len() > 1 {
                (idx as f64) / (n_dates - 1.0)
            } else {
                0.0
            };
            let row = tickers
                .iter()
                .map(|tk| {
                    let base = Self::base_price(tk);
                    if is_historical_event_window {
                        // Deterministic regime-dependent historical crisis shock over the window:
                        // equities/semis/tech/FX draw down smoothly; defensive bonds/gold/VIX rise.
                        let is_yen_window = d.year() == 2024 && d.month() == 8;
                        let cum_shock = match tk.as_str() {
                            "NVDA" | "SMH" | "XLK" => {
                                if is_yen_window {
                                    -0.14
                                } else {
                                    -0.22
                                }
                            }
                            "SPY" | "ACWI" | "EFA" => {
                                if is_yen_window {
                                    -0.08
                                } else {
                                    -0.14
                                }
                            }
                            "EWJ" | "7203.T" | "6758.T" => {
                                if is_yen_window {
                                    -0.18
                                } else {
                                    -0.11
                                }
                            }
                            "USDJPY=X" => {
                                if is_yen_window {
                                    -0.09
                                } else {
                                    -0.03
                                }
                            }
                            "D05.SI" | "0700.HK" => -0.10,
                            "SHY" => 0.015,
                            "TLT" => 0.06,
                            "GLD" => 0.04,
                            "^VIX" | "^VIX3M" => 0.65,
                            "^TNX" => -0.08,
                            _ => -0.09,
                        };
                        let jitter = Self::step_ret(tk, day_idx % 500, 0.12);
                        (base * (1.0 + cum_shock * frac + jitter * 0.15)).max(0.5)
                    } else {
                        // Deterministic small drift by trading day so Mon vs Fri marks differ realistically.
                        let wiggle = Self::step_ret(tk, day_idx % 500, 0.35);
                        (base * (1.0 + wiggle)).max(0.5)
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

struct ZeroCallGemini;

#[async_trait]
impl GeminiTransport for ZeroCallGemini {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        panic!("Unexpected paid Gemini call in zero-cost parity test!");
    }

    async fn generate_content_single_attempt(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        panic!("Unexpected paid Gemini single-attempt call in zero-cost parity test!");
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

struct ParityHarness {
    app: Router,
    passcode: String,
    mcp_key: String,
    _spa: TempSpa,
}

impl ParityHarness {
    fn new(predictive_enabled: bool) -> Self {
        Self::with_market(predictive_enabled, Arc::new(SyntheticMultiAssetMarket))
    }

    fn with_market(predictive_enabled: bool, market: Arc<dyn MarketDataProvider>) -> Self {
        let mcp_key = "parity-test-admin-key-9999".to_string();
        let config = Config {
            predictive_stress_enabled: predictive_enabled,
            predictive_stress_allow_search: false,
            predictive_stress_max_attempts: 3,
            predictive_stress_max_refresh_usd: 0.20,
            predictive_stress_monthly_cap_usd: 5.00,
            mcp_api_key: Some(mcp_key.clone()),
            public_base_url: Some("https://nami.example".to_string()),
            ..Config::default()
        };
        let passcode = "parity-admin-passcode".to_string();
        let store = Arc::new(InMemoryFirestoreStore::new());
        let warm_cache = Arc::new(WarmCache::with_stores(None, None));
        let deps = Arc::new(ScenarioEngineDeps {
            config: config.clone(),
            market,
            warm_cache,
            scenario_cache: Arc::new(InMemoryCache::new()),
            decomposition_cache: Arc::new(InMemoryCache::new()),
            single_flight: Arc::new(ScenarioSingleFlight::new()),
        });
        let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
        let metrics_fetcher: MetricsFetcherFn = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
        let spa = TempSpa::new();
        let state = AppState {
            config: config.clone(),
            deps,
            store,
            gemini_transport: Arc::new(ZeroCallGemini),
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
        let app = build_router(state);
        Self {
            app,
            passcode,
            mcp_key,
            _spa: spa,
        }
    }

    async fn mint_oauth_token(&self, scope: &str) -> String {
        let redirect_uri = "https://client.example/oauth/callback";
        let (st_reg, reg) = self
            .api(
                Method::POST,
                "/oauth/register",
                None,
                Some(json!({
                    "client_name": "Parity Test Client",
                    "redirect_uris": [redirect_uri],
                    "token_endpoint_auth_method": "none"
                })),
            )
            .await;
        assert_eq!(st_reg, StatusCode::CREATED, "DCR failed: {reg}");
        let client_id = reg["client_id"].as_str().unwrap().to_string();

        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk-parity-scope-test";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let scope_enc = scope.replace(':', "%3A").replace(' ', "+");
        let auth_url = format!(
            "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state=st1&scope={scope_enc}&resource=https%3A%2F%2Fnami.example%2Fmcp"
        );
        let req_get = Request::builder()
            .method(Method::GET)
            .uri(&auth_url)
            .header("host", "nami.example")
            .body(Body::empty())
            .unwrap();
        let (st_get, hdr_get, html_val) = self.send(req_get).await;
        assert_eq!(st_get, StatusCode::OK);
        let csrf_cookie = hdr_get
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let html = html_val.as_str().unwrap();
        let marker = "name=\"csrf_token\" value=\"";
        let idx = html.find(marker).expect("csrf_token hidden input") + marker.len();
        let end = html[idx..].find('"').unwrap() + idx;
        let csrf_token = &html[idx..end];

        let form = format!(
            "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state=st1&scope={scope_enc}&resource=https%3A%2F%2Fnami.example%2Fmcp&csrf_token={csrf_token}&passcode={}&decision=approve",
            self.passcode
        );
        let req_post = Request::builder()
            .method(Method::POST)
            .uri("/oauth/authorize")
            .header("host", "nami.example")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, &csrf_cookie)
            .body(Body::from(form))
            .unwrap();
        let (st_post, hdr_post, _) = self.send(req_post).await;
        assert_eq!(st_post, StatusCode::FOUND);
        let loc = hdr_post.get(LOCATION).unwrap().to_str().unwrap();
        let code = loc
            .split('?')
            .nth(1)
            .unwrap()
            .split('&')
            .find_map(|p| p.strip_prefix("code="))
            .expect("authorization code")
            .to_string();

        let (st_tok, tok_val) = self
            .api(
                Method::POST,
                "/oauth/token",
                None,
                Some(json!({
                    "grant_type": "authorization_code",
                    "code": code,
                    "code_verifier": verifier,
                    "redirect_uri": redirect_uri,
                    "client_id": client_id,
                    "resource": "https://nami.example/mcp"
                })),
            )
            .await;
        assert_eq!(st_tok, StatusCode::OK, "token exchange failed: {tok_val}");
        tok_val["access_token"].as_str().unwrap().to_string()
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, http::HeaderMap, Value) {
        let resp: Response<Body> = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 32 * 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
        (status, headers, val)
    }

    async fn unlock_admin_cookie(&self) -> String {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/unlock")
            .header(CONTENT_TYPE, "application/json")
            .header("origin", "https://nami.example")
            .header("host", "nami.example")
            .body(Body::from(json!({ "passcode": self.passcode }).to_string()))
            .unwrap();
        let (st, headers, _) = self.send(req).await;
        assert_eq!(st, StatusCode::OK);
        headers
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn api(
        &self,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("origin", "https://nami.example")
            .header("host", "nami.example");
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        let req = if let Some(v) = body {
            b.header(CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap()
        } else {
            b.body(Body::empty()).unwrap()
        };
        let (st, _, val) = self.send(req).await;
        (st, val)
    }

    async fn mcp_call(
        &self,
        bearer: Option<&str>,
        method: &str,
        params: Value,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(CONTENT_TYPE, "application/json")
            .header("accept", "application/json");
        if let Some(tok) = bearer {
            b = b.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        });
        let req = b.body(Body::from(body.to_string())).unwrap();
        let (st, _, val) = self.send(req).await;
        (st, val)
    }

    async fn mcp_tool(&self, bearer: &str, name: &str, arguments: Value) -> (bool, Value, String) {
        let (st, val) = self
            .mcp_call(
                Some(bearer),
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "MCP HTTP status error for {name}: {val}"
        );
        let is_err = val["result"]["isError"].as_bool().unwrap_or(false);
        let text = val["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let sc = val["result"]["structuredContent"].clone();
        (is_err, sc, text)
    }
}

#[tokio::test]
async fn mcp_tool_catalog_schema_matrix_flag_states_and_access_controls() {
    // 1. Flag OFF -> strictly 34 tools, direct predictive tool call rejected!
    let h_off = ParityHarness::new(false);
    let (st_unauth, _) = h_off.mcp_call(None, "tools/list", json!({})).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (st_init_off, init_off) = h_off
        .mcp_call(
            Some(&h_off.mcp_key),
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "parity-check", "version": "1.0" }
            }),
        )
        .await;
    assert_eq!(st_init_off, StatusCode::OK);
    assert_eq!(init_off["result"]["serverInfo"]["version"], "0.3.0");
    assert!(init_off["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("37"));

    let (st_list_off, list_off) = h_off
        .mcp_call(Some(&h_off.mcp_key), "tools/list", json!({}))
        .await;
    assert_eq!(st_list_off, StatusCode::OK);
    let tools_off = list_off["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools_off.len(),
        37,
        "flag-off full mode must expose exactly 37 tools"
    );
    assert!(list_off["result"]["nextCursor"].is_null());

    // Direct call to gated predictive tool when flag is OFF must return isError=true.
    let (pred_err, _, pred_txt) = h_off
        .mcp_tool(
            &h_off.mcp_key,
            "run_predictive_stress_baseline",
            json!({ "selector": { "portfolio_key": "us_tech_growth" } }),
        )
        .await;
    assert!(pred_err, "flag-off predictive call must fail: {pred_txt}");

    // 2. Flag ON -> strictly 42 tools (37 + 5 predictive), verify every tool schema & upgraded optimize_portfolio props!
    let h_on = ParityHarness::new(true);
    let (st_list_on, list_on) = h_on
        .mcp_call(Some(&h_on.mcp_key), "tools/list", json!({}))
        .await;
    assert_eq!(st_list_on, StatusCode::OK);
    let tools_on = list_on["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools_on.len(),
        42,
        "flag-on full mode must expose exactly 42 tools"
    );

    let mut names_on: BTreeSet<String> = BTreeSet::new();
    for t in tools_on {
        let name = t["name"].as_str().unwrap().to_string();
        assert!(!t["description"].as_str().unwrap_or("").is_empty());
        assert_eq!(t["inputSchema"]["type"], "object");
        names_on.insert(name);
    }
    assert_eq!(names_on.len(), 42, "duplicate tool names in tools/list");

    // Verify upgraded optimize_portfolio advertises full wealth/household/selector schema!
    let opt_tool = tools_on
        .iter()
        .find(|t| t["name"] == "optimize_portfolio")
        .expect("optimize_portfolio registered");
    let opt_props = opt_tool["inputSchema"]["properties"].as_object().unwrap();
    for required_prop in [
        "portfolio_id",
        "group_id",
        "dynamic_group_id",
        "portfolio_ids",
        "tag_filter",
        "position_ids",
        "snapshot_id",
        "include_proxies",
        "privacy_mode",
        "benchmark",
        "reporting_currency",
        "share_rounding_mode",
        "household_constraints",
        "max_turnover",
        "max_weight",
        "as_of_date",
    ] {
        assert!(
            opt_props.contains_key(required_prop),
            "optimize_portfolio missing advertised schema prop '{required_prop}'"
        );
    }

    // 3. Narrow OAuth 2.1 + PKCE + DCR scope check: read-only token (`portfolio:read`)
    //    succeeds on reads and is denied on writes & optimize!
    let read_only_tok = h_on.mint_oauth_token("portfolio:read").await;

    let (ro_ok_err, _, _) = h_on
        .mcp_tool(&read_only_tok, "list_portfolios", json!({}))
        .await;
    assert!(!ro_ok_err, "portfolio:read should allow list_portfolios");

    let (ro_write_err, _, ro_write_txt) = h_on
        .mcp_tool(
            &read_only_tok,
            "manage_portfolio_groups",
            json!({ "action": "create", "name": "Blocked Group", "member_portfolio_ids": [] }),
        )
        .await;
    assert!(
        ro_write_err && ro_write_txt.to_lowercase().contains("scope"),
        "read-only scope must be denied write group creation: {ro_write_txt}"
    );

    let (ro_opt_err, _, ro_opt_txt) = h_on
        .mcp_tool(
            &read_only_tok,
            "optimize_portfolio",
            json!({ "portfolio_key": "us_tech_growth", "goal": "min_volatility" }),
        )
        .await;
    assert!(
        ro_opt_err && ro_opt_txt.to_lowercase().contains("scope"),
        "read-only scope must be denied optimize_portfolio: {ro_opt_txt}"
    );

    // 4. Visitor (no admin cookie) receives 403 on all private HTTP wealth endpoints!
    for uri in [
        "/api/groups",
        "/api/tags",
        "/api/optimizations",
        "/api/predictive-stress/status",
    ] {
        let (st_vis, _) = h_on.api(Method::GET, uri, None, None).await;
        assert_eq!(
            st_vis,
            StatusCode::FORBIDDEN,
            "visitor must get 403 on {uri}"
        );
    }

    let _ = UsageTokens::default();
}

#[tokio::test]
async fn end_to_end_synthetic_household_four_demos_reconciliation_and_http_mcp_parity() {
    let h = ParityHarness::new(true);
    let cookie = h.unlock_admin_cookie().await;

    // Seed fictional multi-asset household books via admin API (Japan A, Japan B, Singapore, Wallet,
    // plus Independent Consolidated Snapshot & Ambiguous Overlap fixture).
    let (st_ja, ja_rec) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Japan A",
                "description": "Synthetic personal Japan brokerage",
                "owner_label": "Personal",
                "holdings_mode": "shares",
                "reporting_currency": "JPY",
                "account": "JP-Broker-A",
                "positions": [
                    {
                        "position_id": "ja_toyota_nisa",
                        "instrument_name": "Toyota Motor (NISA)",
                        "ticker": "7203.T",
                        "asset_class": "jp_equity",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "account": "JP-Broker-A",
                        "owner_label": "Personal",
                        "tax_wrapper": "NISA",
                        "tags": ["Japan", "Core"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "ja_toyota_tax",
                        "instrument_name": "Toyota Motor (Taxable)",
                        "ticker": "7203.T",
                        "asset_class": "jp_equity",
                        "input_mode": "shares",
                        "quantity": 200.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "account": "JP-Broker-A",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["Japan", "Tactical"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "ja_nvda",
                        "instrument_name": "NVIDIA Corp",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 40.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "JP-Broker-A",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["AI", "Semiconductors", "Core"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "ja_jpfund",
                        "instrument_name": "Rakuten Plus All Country",
                        "ticker": "RAKUTEN-AC",
                        "asset_class": "jp_mutual_fund",
                        "input_mode": "fund_units",
                        "quantity": 1000000.0,
                        "unit_multiplier": 0.0001,
                        "currency": "JPY",
                        "manual_price": 24500.0,
                        "avg_acquisition_price": 21000.0,
                        "account": "JP-Broker-A",
                        "owner_label": "Personal",
                        "tax_wrapper": "NISA",
                        "tags": ["Global", "Core"],
                        "valuation_method": "manual_price"
                    },
                    {
                        "position_id": "ja_cash_jpy",
                        "instrument_name": "JPY Cash",
                        "ticker": "CASH:JPY",
                        "asset_class": "cash",
                        "input_mode": "monetary_balance",
                        "quantity": 1500000.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "account": "JP-Broker-A",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["Cash"],
                        "valuation_method": "cash_par"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_ja, StatusCode::OK, "Japan A create failed: {ja_rec}");
    let ja_id = ja_rec["id"].as_str().unwrap().to_string();

    let (st_jb, jb_rec) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Japan B",
                "description": "Synthetic spouse retirement & manual valuation book",
                "owner_label": "Spouse",
                "holdings_mode": "shares",
                "reporting_currency": "JPY",
                "account": "JP-Pension-B",
                "positions": [
                    {
                        "position_id": "jb_pension",
                        "instrument_name": "DC Foreign Equity Index Open",
                        "ticker": "DC-FOREIGN-EQ",
                        "asset_class": "dc_pension",
                        "input_mode": "manual_valuation",
                        "quantity": 1.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "manual_market_value": 4000000.0,
                        "account": "JP-Pension-B",
                        "owner_label": "Spouse",
                        "tax_wrapper": "Retirement",
                        "liquidity_tier": "retirement",
                        "tags": ["Retirement", "Global"],
                        "valuation_method": "manual_total"
                    },
                    {
                        "position_id": "jb_manual_private",
                        "instrument_name": "Synthetic Private Note",
                        "ticker": "PRIV-NOTE-01",
                        "asset_class": "manual_asset",
                        "input_mode": "manual_valuation",
                        "quantity": 1.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "manual_market_value": 1500000.0,
                        "account": "JP-Pension-B",
                        "owner_label": "Spouse",
                        "liquidity_tier": "restricted",
                        "tags": ["Private"],
                        "valuation_method": "manual_total"
                    },
                    {
                        "position_id": "jb_liability",
                        "instrument_name": "Synthetic Margin Loan",
                        "ticker": "LIAB-LOAN",
                        "asset_class": "liability",
                        "input_mode": "monetary_balance",
                        "quantity": 500000.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "account": "JP-Pension-B",
                        "owner_label": "Spouse",
                        "is_liability": true,
                        "tags": ["Liability"],
                        "valuation_method": "cash_par"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_jb, StatusCode::OK, "Japan B create failed: {jb_rec}");
    let jb_id = jb_rec["id"].as_str().unwrap().to_string();

    let (st_sg, sg_rec) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Singapore",
                "description": "Synthetic Singapore brokerage",
                "owner_label": "Personal",
                "holdings_mode": "shares",
                "reporting_currency": "SGD",
                "account": "SG-Broker-1",
                "positions": [
                    {
                        "position_id": "sg_dbs",
                        "instrument_name": "DBS Group Holdings",
                        "ticker": "D05.SI",
                        "asset_class": "sg_equity",
                        "input_mode": "shares",
                        "quantity": 500.0,
                        "unit_multiplier": 1.0,
                        "currency": "SGD",
                        "account": "SG-Broker-1",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["Singapore", "Income"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "sg_nvda",
                        "instrument_name": "NVIDIA Corp",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 25.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "SG-Broker-1",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["AI", "Semiconductors"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "sg_tencent",
                        "instrument_name": "Tencent Holdings",
                        "ticker": "0700.HK",
                        "asset_class": "hk_equity",
                        "input_mode": "shares",
                        "quantity": 200.0,
                        "unit_multiplier": 1.0,
                        "currency": "HKD",
                        "account": "SG-Broker-1",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["HK", "Tech"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "sg_cash_sgd",
                        "instrument_name": "SGD Cash",
                        "ticker": "CASH:SGD",
                        "asset_class": "cash",
                        "input_mode": "monetary_balance",
                        "quantity": 10000.0,
                        "unit_multiplier": 1.0,
                        "currency": "SGD",
                        "account": "SG-Broker-1",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "tags": ["Cash"],
                        "valuation_method": "cash_par"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_sg, StatusCode::OK, "Singapore create failed: {sg_rec}");
    let sg_id = sg_rec["id"].as_str().unwrap().to_string();

    let (st_wl, wl_rec) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Wallet",
                "description": "Synthetic digital asset wallet",
                "owner_label": "Personal",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "account": "Cold-Wallet",
                "positions": [
                    {
                        "position_id": "wl_btc",
                        "instrument_name": "Bitcoin",
                        "ticker": "BTC",
                        "asset_class": "crypto_btc",
                        "input_mode": "crypto_quantity",
                        "quantity": 0.25,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "Cold-Wallet",
                        "owner_label": "Personal",
                        "tags": ["DigitalAssets"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "wl_eth",
                        "instrument_name": "Ethereum",
                        "ticker": "ETH",
                        "asset_class": "crypto_eth",
                        "input_mode": "crypto_quantity",
                        "quantity": 2.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "Cold-Wallet",
                        "owner_label": "Personal",
                        "tags": ["DigitalAssets"],
                        "valuation_method": "direct_market"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_wl, StatusCode::OK, "Wallet create failed: {wl_rec}");
    let wl_id = wl_rec["id"].as_str().unwrap().to_string();

    // Independent Consolidated Snapshot book (tagged aggregate/consolidated -> guard must block
    // summing it with its source books!).
    let (st_cs, cs_rec) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Consolidated Snapshot",
                "description": "Independent historical consolidated snapshot",
                "holdings_mode": "shares",
                "reporting_currency": "JPY",
                "tags": ["consolidated", "aggregate"],
                "positions": [
                    {
                        "position_id": "cs_nvda",
                        "instrument_name": "NVIDIA Corp",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 65.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "JP-Broker-A",
                        "tags": ["AI"],
                        "valuation_method": "direct_market"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_cs, StatusCode::OK);
    let cs_id = cs_rec["id"].as_str().unwrap().to_string();

    // =========================================================================
    // DEMO 1: "Combine my Japan and Singapore books in JPY. Show overlapping
    //          holdings and anything missing from risk coverage."
    // =========================================================================
    let (grp_err, grp_sc, grp_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "manage_portfolio_groups",
            json!({
                "action": "create",
                "group": {
                    "name": "Japan + Singapore Household",
                    "kind": "static",
                    "member_portfolio_ids": [&ja_id, &jb_id, &sg_id],
                    "reporting_currency": "JPY"
                }
            }),
        )
        .await;
    assert!(!grp_err, "group create failed: {grp_txt}");
    let jp_sg_gid = grp_sc["group"]["id"]
        .as_str()
        .or_else(|| grp_sc["id"].as_str())
        .unwrap()
        .to_string();

    // Verify Wallet crypto alias pricing (BTC -> BTC-USD, ETH -> ETH-USD) works cleanly!
    let (wl_val_err, wl_val_sc, wl_val_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_id": &wl_id, "reporting_currency": "USD" }),
        )
        .await;
    assert!(!wl_val_err, "wallet valuation failed: {wl_val_txt}");
    assert!(
        wl_val_sc["nav"].as_f64().unwrap() > 20_000.0,
        "BTC/ETH alias valuation should resolve live USD prices: {wl_val_sc}"
    );

    // Guard check: summing Consolidated Snapshot + Japan A must be REJECTED!
    let (agg_err, _, agg_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_ids": [&ja_id, &cs_id], "reporting_currency": "JPY" }),
        )
        .await;
    assert!(
        agg_err && agg_txt.to_lowercase().contains("aggregate"),
        "aggregate + source double-count must be blocked: {agg_txt}"
    );

    // Demo 1 valuation via BOTH HTTP and MCP -> verify exact reconciliation & HTTP == MCP parity!
    let (st_val_http, val_http) = h
        .api(
            Method::POST,
            "/api/valuation/mtm",
            Some(&cookie),
            Some(json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY" })),
        )
        .await;
    assert_eq!(
        st_val_http,
        StatusCode::OK,
        "HTTP valuation failed: {val_http}"
    );

    let (val_mcp_err, val_mcp, val_mcp_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY" }),
        )
        .await;
    assert!(!val_mcp_err, "MCP valuation failed: {val_mcp_txt}");

    let nav_http = val_http["nav"].as_f64().unwrap();
    let nav_mcp = val_mcp["nav"].as_f64().unwrap();
    let gross_http = val_http["gross_assets"].as_f64().unwrap();
    let liab_http = val_http["total_liabilities"].as_f64().unwrap();
    assert!(
        (nav_http - nav_mcp).abs() < 1e-6,
        "HTTP vs MCP NAV mismatch"
    );
    assert!(
        ((gross_http - liab_http) - nav_http).abs() < 1e-4,
        "Accounting identity Gross - Liabilities = Net failed"
    );
    assert!(
        val_http["coverage"]["accounting_net_assets_check_gap"]
            .as_f64()
            .unwrap()
            .abs()
            < 1e-6
    );
    // Verify JP mutual fund 1,000,000 units * 0.0001 * 24,500 = 2,450,000 JPY!
    let jpf = val_http["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["ticker"] == "RAKUTEN-AC")
        .unwrap();
    assert!((jpf["reporting_market_value"].as_f64().unwrap() - 2_450_000.0).abs() < 1e-4);
    assert_eq!(jpf["risk_coverage_status"], "proxy_modeled");
    // Verify unmodeled manual asset stays on balance sheet AND unmodeled_weight > 0!
    let priv_pos = val_http["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["ticker"] == "PRIV-NOTE-01")
        .unwrap();
    assert!((priv_pos["reporting_market_value"].as_f64().unwrap() - 1_500_000.0).abs() < 1e-4);
    assert_eq!(priv_pos["risk_coverage_status"], "unmodeled");
    assert!(val_http["coverage"]["unmodeled_weight"].as_f64().unwrap() > 0.0);
    assert_eq!(
        val_http["run_manifest"]["input_pin_hash"],
        val_mcp["run_manifest"]["input_pin_hash"]
    );

    // Demo 1 Risk Analytics -> overlapping holdings (`NVDA`) & HTTP == MCP parity!
    let (st_risk_http, risk_http) = h
        .api(
            Method::POST,
            "/api/risk/analytics",
            Some(&cookie),
            Some(json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY" })),
        )
        .await;
    assert_eq!(
        st_risk_http,
        StatusCode::OK,
        "HTTP risk failed: {risk_http}"
    );
    let (risk_mcp_err, risk_mcp, risk_mcp_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "get_risk_analytics",
            json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY" }),
        )
        .await;
    assert!(!risk_mcp_err, "MCP risk failed: {risk_mcp_txt}");
    assert!(
        (risk_http["annualized_vol"].as_f64().unwrap()
            - risk_mcp["annualized_vol"].as_f64().unwrap())
        .abs()
            < 1e-9
    );
    let overlaps = risk_mcp["overlapping_exposures"].as_array().unwrap();
    assert!(
        overlaps.iter().any(|o| o["ticker"] == "NVDA"),
        "NVDA overlap across Japan A and Singapore must be detected: {overlaps:?}"
    );

    // Verify dynamic Boolean tag group ("AI AND NOT Cash") + analyze_by_tags non-additive check!
    let (tag_err, _, tag_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "manage_tags",
            json!({
                "action": "create",
                "tag": {
                    "id": "tag_ai",
                    "name": "AI",
                    "category": "theme",
                    "color": "#5B8DEF",
                    "description": "Artificial Intelligence theme"
                }
            }),
        )
        .await;
    assert!(!tag_err, "manage_tags create failed: {tag_txt}");

    let (ana_err, ana_sc, ana_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "analyze_by_tags",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "mode": "overlapping_thematic"
            }),
        )
        .await;
    assert!(!ana_err, "analyze_by_tags failed: {ana_txt}");
    assert!((ana_sc["consolidated_nav"].as_f64().unwrap() - nav_http).abs() < 1e-4);

    // Verify valuation date RunManifest: explicit backdated `as_of_date` vs default differs
    // transparently and labels `holdings_basis == "current_units_revalued_historically"`!
    let back_date = (latest_market_date() - ChronoDuration::days(10))
        .format("%Y-%m-%d")
        .to_string();
    let (dated_err, dated_sc, dated_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "as_of_date": &back_date
            }),
        )
        .await;
    assert!(!dated_err, "dated valuation failed: {dated_txt}");
    assert_eq!(
        dated_sc["run_manifest"]["holdings_basis"],
        "current_units_revalued_historically"
    );
    assert_eq!(dated_sc["run_manifest"]["requested_as_of_date"], back_date);
    assert_eq!(
        val_mcp["run_manifest"]["holdings_basis"],
        "current_units_live"
    );

    // =========================================================================
    // DEMO 2: "Run the stress pack and compare an AI investment slowdown with
    //          a yen carry unwind. Which positions drive the losses?"
    // =========================================================================
    let (sp_mcp_err, sp_mcp, sp_mcp_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "run_stress_pack",
            json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY" }),
        )
        .await;
    assert!(!sp_mcp_err, "MCP run_stress_pack failed: {sp_mcp_txt}");
    let sp_pack = &sp_mcp["stress_pack"];
    let sp_scenarios = sp_pack["scenarios"].as_array().unwrap();
    assert!(sp_scenarios.len() >= 2);
    assert!(sp_pack["run_manifest"].is_object());
    // Also verify reverse stress & what-if & report MCP smoke calls!
    let (rev_err, rev_sc, rev_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "run_reverse_stress_test",
            json!({ "group_id": &jp_sg_gid, "reporting_currency": "JPY", "target_loss_pct": -0.15 }),
        )
        .await;
    assert!(!rev_err, "reverse stress failed: {rev_txt}");
    assert!(rev_sc["run_manifest"].is_object());

    let (wi_err, wi_sc, wi_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "simulate_what_if",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "actions": [{ "type": "cashflow", "amount_reporting": 1000000.0, "currency": "JPY" }]
            }),
        )
        .await;
    assert!(!wi_err, "simulate_what_if failed: {wi_txt}");
    assert!(wi_sc["nav_delta"].as_f64().unwrap() > 999_000.0);

    let (rep_err, _, rep_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "generate_portfolio_report",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "include_risk": true,
                "include_stress": true
            }),
        )
        .await;
    assert!(!rep_err, "generate_portfolio_report failed: {rep_txt}");

    // =========================================================================
    // DEMO 3: "Reduce stress losses with at most 10% one-way turnover. Show the
    //          binding constraints, share rounding and cash impact. Explain any
    //          impossibility."
    // =========================================================================
    let opt_args = json!({
        "group_id": &jp_sg_gid,
        "reporting_currency": "JPY",
        "goal": "stress_hardened",
        "book_mode": "long_only",
        "max_weight": 0.40,
        "max_turnover": 0.10,
        "min_position_weight": 0.0,
        "share_rounding_mode": "integer",
        "household_constraints": {
            "preserve_wrappers": ["NISA", "Retirement"],
            "available_cash_only": true
        },
        "include_frontier": true
    });
    let (st_opt_http, opt_http) = h
        .api(
            Method::POST,
            "/api/portfolios/optimize",
            Some(&cookie),
            Some(opt_args.clone()),
        )
        .await;
    assert_eq!(
        st_opt_http,
        StatusCode::OK,
        "HTTP optimize failed: {opt_http}"
    );

    let (opt_mcp_err, opt_mcp, opt_mcp_txt) =
        h.mcp_tool(&h.mcp_key, "optimize_portfolio", opt_args).await;
    assert!(!opt_mcp_err, "MCP optimize failed: {opt_mcp_txt}");

    // Strict HTTP <-> MCP numerical parity on optimization!
    assert_eq!(opt_http["feasible"], opt_mcp["feasible"]);
    assert_eq!(opt_http["solver_status"], opt_mcp["solver_status"]);
    let to_http = opt_http["turnover_one_way"].as_f64().unwrap();
    let to_mcp = opt_mcp["turnover_one_way"].as_f64().unwrap();
    assert!((to_http - to_mcp).abs() < 1e-8);
    if opt_http["feasible"].as_bool().unwrap() {
        assert!(
            to_http <= 0.10 + 1e-8,
            "feasible optimizer exceeded 10% turnover cap: {to_http}"
        );
    }
    assert!(opt_http["executable_plan"].is_object());
    assert!(opt_http["run_manifest"].is_object());

    // Now test an INFEASIBLE cap (max_weight=0.10 with 10% max_turnover on concentrated book)
    // and verify proven_infeasible, min_required_turnover, trade_ready=false, and blocked save-target!
    let (infeas_err, infeas_sc, _) = h
        .mcp_tool(
            &h.mcp_key,
            "optimize_portfolio",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "goal": "stress_hardened",
                "book_mode": "long_only",
                "max_weight": 0.14,
                "max_turnover": 0.05,
                "include_frontier": true
            }),
        )
        .await;
    assert!(
        !infeas_err,
        "infeasible solve should return structured infeasibility report"
    );
    assert_eq!(
        infeas_sc["feasible"], false,
        "expected infeasible: {infeas_sc}"
    );
    assert_eq!(
        infeas_sc["trade_ready"], false,
        "expected not trade_ready: {infeas_sc}"
    );
    assert!(
        infeas_sc["min_required_turnover"].as_f64().unwrap_or(0.0) > 0.05,
        "expected min_required_turnover > 0.05: {infeas_sc}"
    );
    assert!(
        !infeas_sc["conflicting_constraints"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .is_empty(),
        "expected conflicting_constraints: {infeas_sc}"
    );

    // Saving infeasible run as new portfolio via save_as_portfolio_name must be BLOCKED!
    let (save_blk_err, _, save_blk_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "optimize_portfolio",
            json!({
                "group_id": &jp_sg_gid,
                "reporting_currency": "JPY",
                "goal": "stress_hardened",
                "book_mode": "long_only",
                "max_weight": 0.14,
                "max_turnover": 0.05,
                "save_as_portfolio_name": "Should Be Blocked"
            }),
        )
        .await;
    assert!(
        save_blk_err && save_blk_txt.to_lowercase().contains("not trade-ready"),
        "blocked save expected: {save_blk_txt}"
    );

    // Smoke-check manage_optimizations list!
    let (mo_err, _, mo_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "manage_optimizations",
            json!({ "action": "list" }),
        )
        .await;
    assert!(!mo_err, "manage_optimizations list failed: {mo_txt}");

    // =========================================================================
    // DEMO 4: "Compare one-week 99% ES before and after a valid hypothetical
    //          change on the same simulated paths, with no paid AI calls."
    // =========================================================================
    let var_payload = json!({
        "selector": { "group_id": &jp_sg_gid, "reporting_currency": "JPY" },
        "reporting_currency": "JPY",
        "num_paths": 2000,
        "seed": 42,
        "hypothetical_edits": [
            { "action": "add_cash", "ticker": "CASH", "notional_reporting": 3000000.0, "currency": "JPY" }
        ],
        "hypothetical_label": "Add 3M JPY cash buffer"
    });
    let (st_var_http, var_http) = h
        .api(
            Method::POST,
            "/api/predictive-stress/baseline",
            Some(&cookie),
            Some(var_payload.clone()),
        )
        .await;
    assert_eq!(
        st_var_http,
        StatusCode::OK,
        "HTTP VaR baseline failed: {var_http}"
    );
    let (var_mcp_err, var_mcp, var_mcp_txt) = h
        .mcp_tool(&h.mcp_key, "run_predictive_stress_baseline", var_payload)
        .await;
    assert!(!var_mcp_err, "MCP VaR baseline failed: {var_mcp_txt}");
    assert_eq!(var_http["paid_calls"], 0);
    assert_eq!(var_mcp["paid_calls"], 0);
    let ba_http = &var_http["books"][0]["before_after"][0];
    let ba_mcp = &var_mcp["books"][0]["before_after"][0];
    assert!(
        (ba_http["before"]["es_99_reporting"].as_f64().unwrap()
            - ba_mcp["before"]["es_99_reporting"].as_f64().unwrap())
        .abs()
            < 1e-6
    );
    assert!(
        (ba_http["after"]["es_99_reporting"].as_f64().unwrap()
            - ba_mcp["after"]["es_99_reporting"].as_f64().unwrap())
        .abs()
            < 1e-6
    );
    assert!(
        ba_http["after"]["es_99_pct"].as_f64().unwrap()
            < ba_http["before"]["es_99_pct"].as_f64().unwrap(),
        "adding 3M JPY cash must reduce 1W 99% ES % of NAV"
    );

    // =========================================================================
    // RECONCILIATION: Dry-run preview, confirmation guard, partial safety, idempotency
    // =========================================================================
    let csv_import = "ticker,name,quantity,currency,account,tax_wrapper\nNVDA,NVIDIA Corp,45,USD,JP-Broker-A,Taxable\n";
    let (rec_dry_err, rec_dry, rec_dry_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "reconcile_portfolio_data",
            json!({
                "portfolio_id": &ja_id,
                "provider": "csv",
                "raw_text": csv_import,
                "dry_run": true,
                "mark_missing_removed": false
            }),
        )
        .await;
    assert!(!rec_dry_err, "reconcile preview failed: {rec_dry_txt}");
    assert_eq!(rec_dry["changed_count"], 1);
    assert_eq!(rec_dry["removed_count"], 0);

    // Destructive apply without explicit confirm_remove_missing must be rejected!
    let (rec_no_confirm_err, _, _) = h
        .mcp_tool(
            &h.mcp_key,
            "reconcile_portfolio_data",
            json!({
                "portfolio_id": &ja_id,
                "provider": "csv",
                "raw_text": csv_import,
                "dry_run": false,
                "mark_missing_removed": true
            }),
        )
        .await;
    assert!(
        rec_no_confirm_err,
        "destructive apply without explicit confirm_remove_missing must be rejected"
    );

    // Partial import apply with confirm_apply=true must preserve unrelated positions (Toyota, Rakuten fund, Cash)!
    let (rec_apply_err, _, rec_apply_txt) = h
        .mcp_tool(
            &h.mcp_key,
            "reconcile_portfolio_data",
            json!({
                "portfolio_id": &ja_id,
                "provider": "csv",
                "raw_text": csv_import,
                "dry_run": false,
                "mark_missing_removed": false,
                "confirm_apply": true
            }),
        )
        .await;
    assert!(!rec_apply_err, "reconcile apply failed: {rec_apply_txt}");
    // Re-applying identical CSV must be idempotent (0 changes, 0 additions, 0 removals)!
    let (rec_idem_err, rec_idem, _) = h
        .mcp_tool(
            &h.mcp_key,
            "reconcile_portfolio_data",
            json!({
                "portfolio_id": &ja_id,
                "provider": "csv",
                "raw_text": csv_import,
                "dry_run": true,
                "mark_missing_removed": false
            }),
        )
        .await;
    assert!(!rec_idem_err);
    assert_eq!(rec_idem["changed_count"], 0);
    assert_eq!(rec_idem["added_count"], 0);
    assert_eq!(rec_idem["removed_count"], 0);

    // =========================================================================
    // NEGATIVE SELECTOR & DISCRIMINATION CHECKS (never silently fall back to default!)
    // =========================================================================
    // Ambiguous selector: both portfolio_id AND group_id set -> rejected!
    let (amb_err, _, _) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_id": &ja_id, "group_id": &jp_sg_gid }),
        )
        .await;
    assert!(amb_err, "ambiguous selector must fail");

    // Unknown portfolio_id -> rejected (never defaults)!
    let (unk_err, _, _) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_id": "nonexistent_book_999" }),
        )
        .await;
    assert!(unk_err, "unknown portfolio_id must fail");

    // Malformed household_constraints -> rejected (never silently dropped)!
    let (bad_hc_err, _, _) = h
        .mcp_tool(
            &h.mcp_key,
            "optimize_portfolio",
            json!({
                "group_id": &jp_sg_gid,
                "goal": "min_volatility",
                "household_constraints": { "unknown_bogus_field": 123 }
            }),
        )
        .await;
    assert!(bad_hc_err, "malformed household_constraints must fail");

    // Selector discrimination: Japan A vs Singapore must yield strictly different NAV!
    let (_, val_ja, _) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_id": &ja_id, "reporting_currency": "JPY" }),
        )
        .await;
    let (_, val_sg, _) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({ "portfolio_id": &sg_id, "reporting_currency": "JPY" }),
        )
        .await;
    assert!(
        (val_ja["nav"].as_f64().unwrap() - val_sg["nav"].as_f64().unwrap()).abs() > 100_000.0,
        "selecting different portfolios must change results"
    );

    eprintln!(
        "[PARITY SUMMARY] Demo1 JPY NAV={:.0} (Gross={:.0}, Liab={:.0}, Overlaps={}, Unmodeled={:.1}%) | Demo3 Feasible={} Turnover={:.2}% | Demo4 ES99 Before={:.0} After={:.0} (0 AI calls)",
        nav_http,
        gross_http,
        liab_http,
        overlaps.len(),
        val_http["coverage"]["unmodeled_weight"].as_f64().unwrap() * 100.0,
        opt_http["feasible"],
        to_http * 100.0,
        ba_http["before"]["es_99_reporting"].as_f64().unwrap(),
        ba_http["after"]["es_99_reporting"].as_f64().unwrap(),
    );
}

#[tokio::test]
async fn turnover_cap_end_to_end_http_sse_mcp_save_blocking_and_selectors() {
    let h = ParityHarness::new(false);
    let cookie = h.unlock_admin_cookie().await;
    let tok = h
        .mint_oauth_token("portfolio:read portfolio:write optimize:run analytics:run market:read")
        .await;

    let base_holdings = json!({
        "AAPL": 0.36,
        "MSFT": 0.26,
        "GOOG": 0.18,
        "AMZN": 0.12,
        "NVDA": 0.08
    });

    let indep_turnover = |w0: &Value, w1: &Value| -> f64 {
        let m0 = w0.as_object().unwrap();
        let m1 = w1.as_object().unwrap();
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        for k in m0.keys().chain(m1.keys()) {
            keys.insert(k.as_str());
        }
        0.5 * keys
            .iter()
            .map(|k| {
                let a = m0.get(*k).and_then(Value::as_f64).unwrap_or(0.0);
                let b = m1.get(*k).and_then(Value::as_f64).unwrap_or(0.0);
                (b - a).abs()
            })
            .sum::<f64>()
    };

    let call_sse_optimize = |payload: &Value| {
        let app = h.app.clone();
        let cookie_s = cookie.clone();
        let body_str = payload.to_string();
        async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/portfolios/optimize-stream")
                .header("origin", "https://nami.example")
                .header("host", "nami.example")
                .header(COOKIE, cookie_s)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body_str))
                .unwrap();
            let resp: Response<Body> = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
            let raw = String::from_utf8(bytes.to_vec()).unwrap();
            let mut done_json: Option<Value> = None;
            for line in raw.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                        if v["stage"] == "done" {
                            done_json = Some(v["result"].clone());
                        }
                    }
                }
            }
            done_json
                .unwrap_or_else(|| panic!("SSE stream must emit a 'done' JSON payload; got: {raw}"))
        }
    };

    // 1. 25% cap / 10% turnover: proven infeasible identically across HTTP, SSE, and OAuth MCP
    let req_25_10 = json!({
        "portfolio_holdings": base_holdings,
        "goal": "min_volatility",
        "book_mode": "long_only",
        "max_weight": 0.25,
        "max_turnover": 0.10,
        "transaction_cost_bps": 0,
        "include_frontier": false
    });
    let (st_http_10, http_10) = h
        .api(
            Method::POST,
            "/api/portfolios/optimize",
            Some(&cookie),
            Some(req_25_10.clone()),
        )
        .await;
    assert_eq!(st_http_10, StatusCode::OK, "http 25/10 failed: {http_10}");
    let sse_10 = call_sse_optimize(&req_25_10).await;
    let (mcp_10_err, mcp_10, mcp_10_text) = h
        .mcp_tool(&tok, "optimize_portfolio", req_25_10.clone())
        .await;
    assert!(
        !mcp_10_err,
        "MCP 25/10 unexpected tool error: {mcp_10_text}"
    );

    for (label, resp) in [("HTTP", &http_10), ("SSE", &sse_10), ("MCP", &mcp_10)] {
        assert_eq!(resp["feasible"], false, "{label} 25/10 must be infeasible");
        assert_eq!(
            resp["trade_ready"], false,
            "{label} 25/10 must not be trade-ready"
        );
        assert_eq!(resp["feasibility_status"], "proven_infeasible", "{label}");
        assert_ne!(resp["solver_status"], "optimal", "{label}");
        assert!(
            (resp["min_required_turnover"].as_f64().unwrap() - 0.12).abs() < 1e-8,
            "{label} min_required_turnover={}",
            resp["min_required_turnover"]
        );
    }
    assert!(
        (http_10["turnover_one_way"].as_f64().unwrap()
            - sse_10["turnover_one_way"].as_f64().unwrap())
        .abs()
            < 1e-10
    );
    assert!(
        (http_10["turnover_one_way"].as_f64().unwrap()
            - mcp_10["turnover_one_way"].as_f64().unwrap())
        .abs()
            < 1e-10
    );
    assert!(
        mcp_10_text.contains("12.00%") && mcp_10_text.contains("2.00 percentage points"),
        "MCP summary must explain 12.00% minimum and 2.00 pp gap: {mcp_10_text}"
    );

    // 2. 25% cap / 12% turnover: valid at exactly 12% across HTTP, SSE, and MCP
    let req_25_12 = json!({
        "portfolio_holdings": base_holdings,
        "goal": "min_volatility",
        "book_mode": "long_only",
        "max_weight": 0.25,
        "max_turnover": 0.12,
        "transaction_cost_bps": 0,
        "include_frontier": false
    });
    let (st_http_12, http_12) = h
        .api(
            Method::POST,
            "/api/portfolios/optimize",
            Some(&cookie),
            Some(req_25_12.clone()),
        )
        .await;
    assert_eq!(st_http_12, StatusCode::OK);
    let sse_12 = call_sse_optimize(&req_25_12).await;
    let (mcp_12_err, mcp_12, mcp_12_text) = h
        .mcp_tool(&tok, "optimize_portfolio", req_25_12.clone())
        .await;
    assert!(!mcp_12_err, "MCP 25/12 error: {mcp_12_text}");
    for (label, resp) in [("HTTP", &http_12), ("SSE", &sse_12), ("MCP", &mcp_12)] {
        assert_eq!(resp["feasible"], true, "{label} 25/12 must be feasible");
        assert_eq!(
            resp["trade_ready"], true,
            "{label} 25/12 must be trade-ready"
        );
        let to = indep_turnover(&base_holdings, &resp["optimized"]["holdings"]);
        assert!(
            (to - 0.12).abs() <= 1e-8,
            "{label} 25/12 independent turnover={to:.10}"
        );
    }

    // 3. 40% / 0%, 40% / 10% (min_volatility), and 40% / 10% (stress_hardened, min_position_weight=0)
    for (name, payload, max_to) in [
        (
            "40/0 min_vol",
            json!({
                "portfolio_holdings": base_holdings,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.40,
                "max_turnover": 0.0,
                "transaction_cost_bps": 0,
                "include_frontier": false
            }),
            0.0_f64,
        ),
        (
            "40/10 min_vol",
            json!({
                "portfolio_holdings": base_holdings,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.40,
                "max_turnover": 0.10,
                "transaction_cost_bps": 0,
                "include_frontier": false
            }),
            0.10_f64,
        ),
        (
            "40/10 stress_hardened min_pos=0",
            json!({
                "portfolio_holdings": base_holdings,
                "goal": "stress_hardened",
                "book_mode": "long_only",
                "max_weight": 0.40,
                "max_turnover": 0.10,
                "min_position_weight": 0,
                "transaction_cost_bps": 0,
                "include_frontier": false
            }),
            0.10_f64,
        ),
    ] {
        let (is_err, resp, txt) = h.mcp_tool(&tok, "optimize_portfolio", payload).await;
        assert!(!is_err, "{name} error: {txt}");
        assert_eq!(resp["feasible"], true, "{name} must be feasible");
        assert_eq!(resp["trade_ready"], true, "{name} must be trade-ready");
        let to = indep_turnover(&base_holdings, &resp["optimized"]["holdings"]);
        assert!(
            to <= max_to + 1e-8,
            "{name} independent to={to:.10} > {max_to}"
        );
    }

    // 4. Deterministic pinned ticker_bounds: 10% infeasible, 12% feasible
    let pinned_tb = json!({
        "AAPL": { "target": 0.25 },
        "MSFT": { "target": 0.25 },
        "GOOG": { "target": 0.20 },
        "AMZN": { "target": 0.17 },
        "NVDA": { "target": 0.13 }
    });
    let (e_p10, r_p10, _) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "portfolio_holdings": base_holdings,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.25,
                "max_turnover": 0.10,
                "transaction_cost_bps": 0,
                "include_frontier": false,
                "ticker_bounds": pinned_tb
            }),
        )
        .await;
    assert!(!e_p10);
    assert_eq!(r_p10["feasible"], false);
    assert_eq!(r_p10["feasibility_status"], "proven_infeasible");

    let (e_p12, r_p12, _) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "portfolio_holdings": base_holdings,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.25,
                "max_turnover": 0.12,
                "transaction_cost_bps": 0,
                "include_frontier": false,
                "ticker_bounds": pinned_tb
            }),
        )
        .await;
    assert!(!e_p12);
    assert_eq!(r_p12["feasible"], true);
    assert_eq!(r_p12["trade_ready"], true);
    assert!((indep_turnover(&base_holdings, &r_p12["optimized"]["holdings"]) - 0.12).abs() <= 1e-8);

    // 5. Server-side save blocking has ZERO side effects in storage
    let (st_lp0, lp0) = h
        .api(Method::GET, "/api/portfolios", Some(&cookie), None)
        .await;
    assert_eq!(st_lp0, StatusCode::OK);
    let pf_count_before = lp0.as_array().unwrap().len();
    let (st_lo0, lo0) = h
        .api(Method::GET, "/api/optimizations", Some(&cookie), None)
        .await;
    assert_eq!(st_lo0, StatusCode::OK);
    let opt_count_before = lo0.as_array().unwrap().len();

    // 5a. MCP save_as_portfolio_name rejected on infeasible 25/10 run
    let mut bad_save_req = req_25_10.clone();
    bad_save_req["save_as_portfolio_name"] = json!("Must Not Save");
    let (save_err, _, save_txt) = h.mcp_tool(&tok, "optimize_portfolio", bad_save_req).await;
    assert!(
        save_err,
        "save_as_portfolio_name on infeasible run must fail"
    );
    assert!(
        save_txt.contains("not trade-ready"),
        "unexpected msg: {save_txt}"
    );

    // 5b. HTTP POST /api/optimizations and MCP manage_optimizations("save") reject infeasible run
    let (st_bad_opt, _) = h
        .api(
            Method::POST,
            "/api/optimizations",
            Some(&cookie),
            Some(json!({ "name": "Bad Run", "response": http_10 })),
        )
        .await;
    assert_eq!(st_bad_opt, StatusCode::UNPROCESSABLE_ENTITY);
    let (mcp_bad_save, _, _) = h
        .mcp_tool(
            &tok,
            "manage_optimizations",
            json!({ "action": "save", "name": "Bad MCP Run", "response": mcp_10 }),
        )
        .await;
    assert!(
        mcp_bad_save,
        "MCP manage_optimizations save on infeasible run must fail"
    );

    // Verify zero side effects in storage
    let (_, lp1) = h
        .api(Method::GET, "/api/portfolios", Some(&cookie), None)
        .await;
    let (_, lo1) = h
        .api(Method::GET, "/api/optimizations", Some(&cookie), None)
        .await;
    assert_eq!(lp1.as_array().unwrap().len(), pf_count_before);
    assert_eq!(lo1.as_array().unwrap().len(), opt_count_before);

    // 5c. Valid 25/12 run saves cleanly
    let (st_good_opt, good_opt) = h
        .api(
            Method::POST,
            "/api/optimizations",
            Some(&cookie),
            Some(json!({ "name": "Valid 25/12 Target", "response": http_12 })),
        )
        .await;
    assert_eq!(st_good_opt, StatusCode::OK, "valid save failed: {good_opt}");

    // 6. Strict selector parity (portfolio_ids, tag_filter) & explicit rejection of malformed args
    let (_, pf_a) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Selector Book A",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "positions": [
                    {
                        "position_id": "pa_aapl",
                        "instrument_name": "Apple",
                        "ticker": "AAPL",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "tags": ["theme:Core"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "pa_msft",
                        "instrument_name": "Microsoft",
                        "ticker": "MSFT",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "tags": ["theme:Core"],
                        "valuation_method": "direct_market"
                    }
                ]
            })),
        )
        .await;
    let id_a = pf_a["id"].as_str().unwrap().to_string();
    let (_, pf_b) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Selector Book B",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "positions": [
                    {
                        "position_id": "pb_nvda",
                        "instrument_name": "NVIDIA",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "tags": ["theme:Growth"],
                        "valuation_method": "direct_market"
                    }
                ]
            })),
        )
        .await;
    let id_b = pf_b["id"].as_str().unwrap().to_string();

    let (e_pids, r_pids, t_pids) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "portfolio_ids": [id_a.clone(), id_b.clone()],
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.60,
                "max_turnover": 0.10,
                "include_frontier": false
            }),
        )
        .await;
    assert!(!e_pids, "portfolio_ids failed: {t_pids}");
    let pids_cur = r_pids["current"]["holdings"].as_object().unwrap();
    assert!(pids_cur.contains_key("AAPL") && pids_cur.contains_key("NVDA"));

    let (e_tag, r_tag, t_tag) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "tag_filter": { "op": "has_tag", "tag": "theme:Core" },
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.70,
                "max_turnover": 0.10,
                "include_frontier": false
            }),
        )
        .await;
    assert!(!e_tag, "tag_filter failed: {t_tag}");
    let tag_cur = r_tag["current"]["holdings"].as_object().unwrap();
    assert!(tag_cur.contains_key("AAPL") && !tag_cur.contains_key("NVDA"));

    // Explicit rejection of malformed / ambiguous parameters
    let (e_empty_pids, _, _) = h
        .mcp_tool(&tok, "optimize_portfolio", json!({ "portfolio_ids": [] }))
        .await;
    assert!(e_empty_pids, "empty portfolio_ids must be rejected");
    let (e_bad_bool, _, _) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({ "portfolio_holdings": base_holdings, "include_frontier": "false" }),
        )
        .await;
    assert!(e_bad_bool, "non-boolean include_frontier must be rejected");
    let (e_conflict_sel, _, _) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({ "position_quantities": { "AAPL": 10.0 }, "portfolio_id": id_a }),
        )
        .await;
    assert!(
        e_conflict_sel,
        "conflicting position_quantities + portfolio_id must be rejected"
    );

    // 7. End-to-end 2-asset integer share rounding via saved portfolios (10@60+10@40 blocked vs 6@100+8@50 valid)
    let (_, pf_int_bad) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "IntBlocked1000",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "positions": [
                    {
                        "position_id": "ib_a",
                        "instrument_name": "Apple",
                        "ticker": "AAPL",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 10.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "manual_price": 60.0,
                        "valuation_method": "manual_price",
                        "risk_proxy": {
                            "mode": "etf_proxy",
                            "proxy_weights": { "AAPL": 1.0 }
                        }
                    },
                    {
                        "position_id": "ib_b",
                        "instrument_name": "Microsoft",
                        "ticker": "MSFT",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 10.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "manual_price": 40.0,
                        "valuation_method": "manual_price",
                        "risk_proxy": {
                            "mode": "etf_proxy",
                            "proxy_weights": { "MSFT": 1.0 }
                        }
                    }
                ]
            })),
        )
        .await;
    let id_int_bad = pf_int_bad["id"].as_str().unwrap().to_string();
    let (e_ib, r_ib, t_ib) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "portfolio_id": id_int_bad,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.50,
                "max_turnover": 0.10,
                "min_position_weight": 0,
                "transaction_cost_bps": 0,
                "share_rounding_mode": "integer",
                "household_constraints": { "min_trade_amount_usd": 0.0, "share_rounding_mode": "integer" },
                "include_frontier": false
            }),
        )
        .await;
    assert!(!e_ib, "IntBlocked MCP error: {t_ib}");
    assert_eq!(r_ib["feasible"], true, "continuous 50/50 must be valid");
    assert_eq!(r_ib["trade_ready"], false, "integer plan must be blocked");
    assert_eq!(r_ib["feasibility_status"], "rounded_plan_infeasible");
    assert_eq!(r_ib["executable_plan"]["rounded_feasible"], false);

    let (_, pf_int_ok) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "IntOk1000",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "positions": [
                    {
                        "position_id": "io_a",
                        "instrument_name": "Apple",
                        "ticker": "AAPL",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 6.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "manual_price": 100.0,
                        "valuation_method": "manual_price",
                        "risk_proxy": {
                            "mode": "etf_proxy",
                            "proxy_weights": { "AAPL": 1.0 }
                        }
                    },
                    {
                        "position_id": "io_b",
                        "instrument_name": "Microsoft",
                        "ticker": "MSFT",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 8.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "manual_price": 50.0,
                        "valuation_method": "manual_price",
                        "risk_proxy": {
                            "mode": "etf_proxy",
                            "proxy_weights": { "MSFT": 1.0 }
                        }
                    }
                ]
            })),
        )
        .await;
    let id_int_ok = pf_int_ok["id"].as_str().unwrap().to_string();
    let (e_io, r_io, t_io) = h
        .mcp_tool(
            &tok,
            "optimize_portfolio",
            json!({
                "portfolio_id": id_int_ok,
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.50,
                "max_turnover": 0.10,
                "min_position_weight": 0,
                "transaction_cost_bps": 0,
                "share_rounding_mode": "integer",
                "household_constraints": { "min_trade_amount_usd": 0.0, "share_rounding_mode": "integer" },
                "include_frontier": false
            }),
        )
        .await;
    assert!(!e_io, "IntOk MCP error: {t_io}");
    assert_eq!(r_io["feasible"], true);
    assert_eq!(r_io["trade_ready"], true);
    assert_eq!(r_io["executable_plan"]["rounded_feasible"], true);
    let io_rows = r_io["executable_plan"]["rows"].as_array().unwrap();
    let aapl_sh = io_rows.iter().find(|r| r["ticker"] == "AAPL").unwrap()["target_shares_rounded"]
        .as_f64()
        .unwrap();
    let msft_sh = io_rows.iter().find(|r| r["ticker"] == "MSFT").unwrap()["target_shares_rounded"]
        .as_f64()
        .unwrap();
    assert!(
        (aapl_sh - 5.0).abs() < 1e-6,
        "expected 5 AAPL shares, got {aapl_sh}"
    );
    assert!(
        (msft_sh - 10.0).abs() < 1e-6,
        "expected 10 MSFT shares, got {msft_sh}"
    );
}

#[tokio::test]
async fn household_lineage_6_6m_jpy_acceptance_and_migration_reversibility() {
    struct FixedAcceptanceMarket;

    #[async_trait]
    impl MarketDataProvider for FixedAcceptanceMarket {
        async fn fetch_weekly_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            SyntheticMultiAssetMarket
                .fetch_weekly_prices(tickers, start, end, lookback_weeks)
                .await
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            _start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            let d2 = end
                .map(|d| d - ChronoDuration::days(1))
                .unwrap_or_else(latest_market_date);
            let d1 = d2 - ChronoDuration::days(1);
            let px = |tk: &str, prev: bool| -> f64 {
                match tk {
                    "7203.T" => {
                        if prev {
                            2_400.0
                        } else {
                            2_500.0
                        }
                    }
                    "6758.T" => {
                        if prev {
                            3_900.0
                        } else {
                            4_000.0
                        }
                    }
                    "D05.SI" => {
                        if prev {
                            39.0
                        } else {
                            40.0
                        }
                    }
                    "BTC-USD" => {
                        if prev {
                            98_000.0
                        } else {
                            100_000.0
                        }
                    }
                    "USDJPY=X" => {
                        if prev {
                            99.0
                        } else {
                            100.0
                        }
                    }
                    "USDSGD=X" => 1.0,
                    "JPYUSD=X" => {
                        if prev {
                            1.0 / 99.0
                        } else {
                            0.01
                        }
                    }
                    _ => 100.0,
                }
            };
            let r1: Vec<f64> = tickers.iter().map(|t| px(t, true)).collect();
            let r2: Vec<f64> = tickers.iter().map(|t| px(t, false)).collect();
            Ok(TimeSeriesMatrix {
                dates: vec![d1, d2],
                columns: tickers.to_vec(),
                rows: vec![r1, r2],
            })
        }
    }

    let h = ParityHarness::with_market(true, Arc::new(FixedAcceptanceMarket));
    let cookie = h.unlock_admin_cookie().await;

    // Seed exact acceptance fixture:
    //   Japan A: 400 x 7203.T @ 2,500 JPY = 1,000,000 JPY
    //   Japan B: 500 x 6758.T @ 4,000 JPY = 2,000,000 JPY
    //   Singapore: 750 x D05.SI @ 40 SGD x 100 JPY/SGD = 3,000,000 JPY
    //   Wallet: 0.05 x BTC-USD @ 100,000 USD x 100 JPY/USD = 500,000 JPY
    //   Legacy Reference View (initially untagged, mimicking reviewed household bug!):
    //     all 4 same holdings PLUS 100,000 JPY standalone cash stored via legacy JPYUSD=X workaround!
    //   Naive sum = 13,100,000 JPY; true resolved total = 6,600,000 JPY.
    let mut created_ids: Vec<String> = Vec::new();
    for body in [
        json!({
            "name": "Japan A",
            "holdings_mode": "shares",
            "reporting_currency": "JPY",
            "holdings": { "7203.T": 1.0 },
            "position_quantities": { "7203.T": 400.0 },
            "positions": [{
                "position_id": "pos_ja_toyota",
                "ticker": "7203.T",
                "instrument_name": "Toyota Motor",
                "asset_class": "jp_equity",
                "input_mode": "shares",
                "quantity": 400.0,
                "currency": "JPY",
                "account": "Japan A"
            }]
        }),
        json!({
            "name": "Japan B",
            "holdings_mode": "shares",
            "reporting_currency": "JPY",
            "holdings": { "6758.T": 1.0 },
            "position_quantities": { "6758.T": 500.0 },
            "positions": [{
                "position_id": "pos_jb_sony",
                "ticker": "6758.T",
                "instrument_name": "Sony Group",
                "asset_class": "jp_equity",
                "input_mode": "shares",
                "quantity": 500.0,
                "currency": "JPY",
                "account": "Japan B"
            }]
        }),
        json!({
            "name": "Singapore",
            "holdings_mode": "shares",
            "reporting_currency": "JPY",
            "holdings": { "D05.SI": 1.0 },
            "position_quantities": { "D05.SI": 750.0 },
            "positions": [{
                "position_id": "pos_sg_dbs",
                "ticker": "D05.SI",
                "instrument_name": "DBS Group",
                "asset_class": "sg_equity",
                "input_mode": "shares",
                "quantity": 750.0,
                "currency": "SGD",
                "account": "Singapore"
            }]
        }),
        json!({
            "name": "Wallet",
            "holdings_mode": "shares",
            "reporting_currency": "JPY",
            "holdings": { "BTC-USD": 1.0 },
            "position_quantities": { "BTC-USD": 0.05 },
            "positions": [{
                "position_id": "pos_wl_btc",
                "ticker": "BTC-USD",
                "instrument_name": "Bitcoin",
                "asset_class": "crypto_btc",
                "input_mode": "crypto_quantity",
                "quantity": 0.05,
                "currency": "USD",
                "account": "Wallet"
            }]
        }),
        json!({
            "name": "Legacy Household View",
            "holdings_mode": "shares",
            "reporting_currency": "JPY",
            "holdings": { "7203.T": 0.15, "6758.T": 0.30, "D05.SI": 0.45, "BTC-USD": 0.08, "JPYUSD=X": 0.02 },
            "position_quantities": { "7203.T": 400.0, "6758.T": 500.0, "D05.SI": 750.0, "BTC-USD": 0.05, "JPYUSD=X": 100000.0 },
            "positions": [
                {
                    "position_id": "pos_snap_toyota",
                    "ticker": "7203.T",
                    "instrument_name": "Toyota Motor",
                    "asset_class": "jp_equity",
                    "input_mode": "shares",
                    "quantity": 400.0,
                    "currency": "JPY",
                    "account": "Legacy Household View"
                },
                {
                    "position_id": "pos_snap_sony",
                    "ticker": "6758.T",
                    "instrument_name": "Sony Group",
                    "asset_class": "jp_equity",
                    "input_mode": "shares",
                    "quantity": 500.0,
                    "currency": "JPY",
                    "account": "Legacy Household View"
                },
                {
                    "position_id": "pos_snap_dbs",
                    "ticker": "D05.SI",
                    "instrument_name": "DBS Group",
                    "asset_class": "sg_equity",
                    "input_mode": "shares",
                    "quantity": 750.0,
                    "currency": "SGD",
                    "account": "Legacy Household View"
                },
                {
                    "position_id": "pos_snap_btc",
                    "ticker": "BTC-USD",
                    "instrument_name": "Bitcoin",
                    "asset_class": "crypto_btc",
                    "input_mode": "crypto_quantity",
                    "quantity": 0.05,
                    "currency": "USD",
                    "account": "Legacy Household View"
                },
                {
                    "position_id": "pos_snap_jpy_cash",
                    "ticker": "JPYUSD=X",
                    "instrument_name": "Yen Cash Deposit",
                    "asset_class": "us_equity",
                    "input_mode": "shares",
                    "quantity": 100000.0,
                    "currency": "USD",
                    "account": "Legacy Household View"
                }
            ]
        }),
    ] {
        let (st, v) = h
            .api(Method::POST, "/api/portfolios", Some(&cookie), Some(body))
            .await;
        assert_eq!(st, StatusCode::OK, "create failed: {v}");
        created_ids.push(v["id"].as_str().unwrap().to_string());
    }
    let [ja_id, jb_id, sg_id, wl_id, snap_id] = [
        created_ids[0].clone(),
        created_ids[1].clone(),
        created_ids[2].clone(),
        created_ids[3].clone(),
        created_ids[4].clone(),
    ];

    // 1. BEFORE migration: default household MUST NOT double-count (never 13.1M!) and MUST flag valuation_unresolved!
    let (st_pre, val_pre) = h
        .api(
            Method::POST,
            "/api/valuation/mtm",
            Some(&cookie),
            Some(json!({ "reporting_currency": "JPY" })),
        )
        .await;
    assert_eq!(
        st_pre,
        StatusCode::OK,
        "pre-migration mtm failed: {val_pre}"
    );
    let pre_nav = val_pre["nav"].as_f64().unwrap();
    assert!(
        (pre_nav - 13_100_000.0).abs() > 1_000_000.0,
        "must NEVER naively double-count to 13,100,000 JPY, got {pre_nav}"
    );
    assert_eq!(
        val_pre["valuation_unresolved"], true,
        "ambiguous legacy overlap must mark valuation_unresolved=true"
    );
    assert!(
        !val_pre["aggregation_conflicts"]
            .as_array()
            .unwrap()
            .is_empty(),
        "must report structured aggregation_conflicts"
    );

    // 2. Preview migration via MCP (read-only dry run -> zero mutations!)
    let (is_err_prev, prev_mcp, _txt_prev) = h
        .mcp_tool(
            &h.mcp_key,
            "reconcile_portfolio_data",
            json!({ "action": "migration_preview" }),
        )
        .await;
    assert!(!is_err_prev, "migration_preview failed: {prev_mcp}");
    assert_eq!(prev_mcp["dry_run"], true);
    assert_eq!(prev_mcp["already_clean"], false);
    assert_eq!(prev_mcp["duplicate_positions_detected"], 4);
    assert_eq!(prev_mcp["unique_snapshot_positions_preserved"], 1);
    assert_eq!(
        prev_mcp["legacy_fx_cash_proposals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        prev_mcp["legacy_fx_cash_proposals"][0]["proposed_ticker"],
        "CASH-JPY"
    );

    // 3. Apply migration via HTTP + verify idempotence on 2nd apply!
    let (st_app, app_res) = h
        .api(
            Method::POST,
            "/api/wealth/migration/apply",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_app, StatusCode::OK, "migration apply failed: {app_res}");
    assert_eq!(app_res["dry_run"], false);
    let backup_id = app_res["backup_id"].as_str().unwrap().to_string();
    assert!(!backup_id.is_empty());

    let (st_app2, app_res2) = h
        .api(
            Method::POST,
            "/api/wealth/migration/apply",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_app2, StatusCode::OK);
    assert_eq!(
        app_res2["already_clean"], true,
        "repeat migration must be idempotent"
    );
    assert!(app_res2["changes"].as_array().unwrap().is_empty());

    // 4. AFTER migration: resolved total is EXACTLY 6,600,000 JPY across default household,
    //    MCP, static group WITHOUT reference snapshot, AND static group WITH reference snapshot!
    let (st_post, val_post) = h
        .api(
            Method::POST,
            "/api/valuation/mtm",
            Some(&cookie),
            Some(json!({ "reporting_currency": "JPY" })),
        )
        .await;
    assert_eq!(st_post, StatusCode::OK);
    assert_eq!(val_post["valuation_unresolved"], false);
    assert!(
        (val_post["nav"].as_f64().unwrap() - 6_600_000.0).abs() < 1e-4,
        "resolved household NAV must equal 6,600,000 JPY, got {}",
        val_post["nav"]
    );
    assert!(
        (val_post["cash_balance"].as_f64().unwrap() - 100_000.0).abs() < 1e-4,
        "unique standalone yen cash must be preserved as 100,000 JPY cash_balance"
    );

    // Find the extracted standalone cash portfolio ID
    let (_, all_pfs) = h
        .api(Method::GET, "/api/portfolios", Some(&cookie), None)
        .await;
    let standalone_id = all_pfs
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Standalone Cash & Balances")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Compare [Japan A, Japan B, Singapore, Wallet, Standalone Cash] WITHOUT vs WITH Reference Snapshot:
    // NAV, daily P&L, local/FX/cross decomposition, and risk weights MUST be identical!
    let (st_no_ref, val_no_ref) = h
        .api(
            Method::POST,
            "/api/valuation/mtm",
            Some(&cookie),
            Some(json!({
                "portfolio_ids": [&ja_id, &jb_id, &sg_id, &wl_id, &standalone_id],
                "reporting_currency": "JPY"
            })),
        )
        .await;
    assert_eq!(st_no_ref, StatusCode::OK);
    let (st_with_ref, val_with_ref) = h
        .api(
            Method::POST,
            "/api/valuation/mtm",
            Some(&cookie),
            Some(json!({
                "portfolio_ids": [&ja_id, &jb_id, &sg_id, &wl_id, &standalone_id, &snap_id],
                "reporting_currency": "JPY"
            })),
        )
        .await;
    assert_eq!(
        st_with_ref,
        StatusCode::OK,
        "with-ref failed: {val_with_ref}"
    );
    assert!((val_no_ref["nav"].as_f64().unwrap() - 6_600_000.0).abs() < 1e-4);
    assert!((val_with_ref["nav"].as_f64().unwrap() - 6_600_000.0).abs() < 1e-4);
    assert!(
        (val_no_ref["daily_pnl"].as_f64().unwrap() - val_with_ref["daily_pnl"].as_f64().unwrap())
            .abs()
            < 1e-6,
        "adding/removing reference view must not change daily P&L"
    );
    assert_eq!(
        val_no_ref["risk_weights"], val_with_ref["risk_weights"],
        "adding/removing reference view must not change risk weights"
    );

    // Verify MCP parity on the exact same selection!
    let (is_err_mcp, val_mcp, _txt_mcp) = h
        .mcp_tool(
            &h.mcp_key,
            "get_mtm_valuation",
            json!({
                "portfolio_ids": [&ja_id, &jb_id, &sg_id, &wl_id, &standalone_id, &snap_id],
                "reporting_currency": "JPY"
            }),
        )
        .await;
    assert!(!is_err_mcp);
    assert!((val_mcp["nav"].as_f64().unwrap() - 6_600_000.0).abs() < 1e-4);

    // 5. Revert migration and verify pre-migration state is restored cleanly!
    let (st_rev, rev_res) = h
        .api(
            Method::POST,
            "/api/wealth/migration/revert",
            Some(&cookie),
            Some(json!({ "backup_id": backup_id })),
        )
        .await;
    assert_eq!(st_rev, StatusCode::OK, "revert failed: {rev_res}");
    assert_eq!(rev_res["reverted"], true);
    let (st_prev_after, prev_after) = h
        .api(
            Method::POST,
            "/api/wealth/migration/preview",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_prev_after, StatusCode::OK);
    assert_eq!(prev_after["already_clean"], false);
    assert_eq!(prev_after["duplicate_positions_detected"], 4);
    assert_eq!(prev_after["unique_snapshot_positions_preserved"], 1);
}

#[tokio::test]
async fn msci_world_stress_hardened_15pct_turnover_frontier_and_trade_unit_contract() {
    let h = ParityHarness::new(true);
    let cookie = h.unlock_admin_cookie().await;

    // Exact UI reproduction: MSCI World, Stress-hardened, default hedge candidates (CASH, TLT, GLD),
    // 25% max single-name weight, 15% max one-way turnover, 0.5% min position weight, JPY reporting,
    // explicit 500,000 NAV, include_frontier=true.
    let req_body = json!({
        "portfolio_key": "msci_world",
        "goal": "stress_hardened",
        "book_mode": "long_only",
        "candidate_tickers": ["CASH", "TLT", "GLD"],
        "max_weight": 0.25,
        "max_turnover": 0.15,
        "min_position_weight": 0.005,
        "transaction_cost_bps": 10.0,
        "portfolio_nav": 500_000.0,
        "reporting_currency": "JPY",
        "share_rounding_mode": "integer",
        "household_constraints": {
            "share_rounding_mode": "integer"
        },
        "include_frontier": true
    });

    let (st, resp) = h
        .api(
            Method::POST,
            "/api/portfolios/optimize",
            Some(&cookie),
            Some(req_body),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "MSCI World optimize failed: {resp}");

    // 1. Continuous turnover MUST obey 15% hard cap (never 28.5%!)
    let cont_to = resp["turnover_one_way"].as_f64().unwrap();
    if resp["feasible"] == true {
        assert!(
            cont_to <= 0.15 + 1e-8,
            "feasible MSCI World run exceeded 15% cap: {:.6}%",
            cont_to * 100.0
        );
    }

    // 2. Every selectable (eligible && feasible) frontier point MUST obey the 15% hard cap!
    let frontier = resp["frontier"].as_array().unwrap();
    for fp in frontier {
        let eligible =
            fp["eligible"].as_bool().unwrap_or(true) && fp["feasible"].as_bool().unwrap_or(true);
        let fp_to = fp["turnover"].as_f64().unwrap();
        if eligible {
            assert!(
                fp_to <= 0.15 + 1e-8,
                "eligible frontier point '{}' exceeded 15% cap: {:.6}%",
                fp["label"],
                fp_to * 100.0
            );
        }
    }

    // 3. Executable trade plan: declared portfolio_nav=500,000 honored (no 100k 5x mismatch!),
    //    marked is_hypothetical_weights=true, CASH has delta_shares=null (never a share purchase!),
    //    AccountFundingCheck.currency matches reporting_currency ("JPY").
    let plan = resp["executable_plan"]
        .as_object()
        .expect("executable_plan present");
    assert_eq!(plan["is_hypothetical_weights"], true);
    assert!(
        (plan["current_nav_reporting"].as_f64().unwrap() - 500_000.0).abs() < 1.0,
        "declared NAV 500,000 must be honored, got {}",
        plan["current_nav_reporting"]
    );
    let rows = plan["rows"].as_array().unwrap();
    if let Some(cash_row) = rows.iter().find(|r| r["ticker"] == "CASH") {
        assert!(
            cash_row["delta_shares"].is_null() && cash_row["current_shares"].is_null(),
            "CASH row must NEVER carry share counts: {cash_row}"
        );
    }
    for chk in plan["account_funding_checks"].as_array().unwrap() {
        assert_eq!(
            chk["currency"].as_str().unwrap(),
            "JPY",
            "AccountFundingCheck currency must match reporting_currency"
        );
    }

    // 4. Weights-only inline book with NO declared portfolio_nav emits hypothetical notionals
    //    without fabricating share counts!
    let (is_err, mcp_w, _txt) = h
        .mcp_tool(
            &h.mcp_key,
            "optimize_portfolio",
            json!({
                "portfolio_holdings": { "AAPL": 0.40, "MSFT": 0.30, "GOOG": 0.30 },
                "goal": "min_volatility",
                "book_mode": "long_only",
                "max_weight": 0.50,
                "max_turnover": 0.10,
                "include_frontier": false,
                "reporting_currency": "USD"
            }),
        )
        .await;
    assert!(!is_err, "inline weights optimize failed: {mcp_w}");
    assert_eq!(mcp_w["feasible"], true);
    if let Some(exec_p) = mcp_w["executable_plan"].as_object() {
        assert_eq!(exec_p["is_hypothetical_weights"], true);
        for row in exec_p["rows"].as_array().unwrap() {
            assert!(
                row["delta_shares"].is_null(),
                "weights-only book without declared NAV must not fabricate share counts: {row}"
            );
        }
    }
}

/// Disposable, zero-cloud, zero-AI local interactive server for browser & MCP QA.
/// Run with:
///   FRONTEND_DIST=../frontend/dist cargo test -p nami-server --test mcp_wealth_parity serve_local_synthetic_demo -- --ignored --nocapture
#[tokio::test]
#[ignore]
async fn serve_local_synthetic_demo() {
    use std::net::SocketAddr;
    let port: u16 = std::env::var("DEMO_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8091);
    let passcode = "demo-local-passcode".to_string();
    let mcp_key = "demo-local-mcp-key".to_string();
    let config = Config {
        predictive_stress_enabled: true,
        predictive_stress_allow_search: false,
        predictive_stress_max_attempts: 3,
        predictive_stress_max_refresh_usd: 0.20,
        predictive_stress_monthly_cap_usd: 5.00,
        mcp_api_key: Some(mcp_key.clone()),
        public_base_url: Some(format!("http://127.0.0.1:{port}")),
        ..Config::default()
    };
    let store = Arc::new(InMemoryFirestoreStore::new());
    let market = Arc::new(SyntheticMultiAssetMarket);
    let warm_cache = Arc::new(WarmCache::with_stores(None, None));
    let deps = Arc::new(ScenarioEngineDeps {
        config: config.clone(),
        market,
        warm_cache,
        scenario_cache: Arc::new(InMemoryCache::new()),
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });
    let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
    let metrics_fetcher: MetricsFetcherFn = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
    let state = AppState {
        config,
        deps,
        store,
        gemini_transport: Arc::new(ZeroCallGemini),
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
        spa_config: SpaConfig::detect(),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    };

    let router = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind local demo port");
    eprintln!("[LOCAL DEMO READY] http://127.0.0.1:{port} (in-memory synthetic, 0 GCP, 0 AI)");

    let max_secs: u64 = std::env::var("DEMO_MAX_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(180);
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::time::sleep(std::time::Duration::from_secs(max_secs)).await;
    })
    .await
    .expect("serve local demo");
}

// ===========================================================================
// Phase 73 Release Blocker Integration Proofs (B, D2, Private Resource Auth, Dated Snapshots)
// ===========================================================================

struct ExactFlatSgdMarket;

#[async_trait]
impl MarketDataProvider for ExactFlatSgdMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        _start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        let end_d = end
            .map(|d| d - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let dates: Vec<NaiveDate> = (0..12)
            .rev()
            .map(|w| end_d - ChronoDuration::weeks(w))
            .collect();
        let rows: Vec<Vec<f64>> = dates
            .iter()
            .map(|_| {
                tickers
                    .iter()
                    .map(|tk| match tk.as_str() {
                        "USDJPY=X" => 150.0,
                        "USDSGD=X" => 1.2586006,
                        _ => 100.0,
                    })
                    .collect()
            })
            .collect();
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
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        let last = end
            .map(|d| d - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let d0 = start.unwrap_or(last - ChronoDuration::days(1));
        let dates = if d0 < last {
            vec![d0, last]
        } else {
            vec![last]
        };
        let rows: Vec<Vec<f64>> = dates
            .iter()
            .map(|_| {
                tickers
                    .iter()
                    .map(|tk| match tk.as_str() {
                        "USDJPY=X" => 150.0,
                        "USDSGD=X" => 1.2586006,
                        _ => 100.0,
                    })
                    .collect()
            })
            .collect();
        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }
}

#[tokio::test]
async fn phase73_blocker_b_multi_account_reconciliation_exact_sgd_nav_uncertain_idempotent_rollback(
) {
    let h = ParityHarness::with_market(false, Arc::new(ExactFlatSgdMarket));
    let cookie = h.unlock_admin_cookie().await;

    // Build 22 positions across 3 source accounts (10 overlapping across accounts + 12 distinct)
    // totaling exactly SGD 373,220.896 (rounds to SGD 373,220.90), plus 1 unique JPY cash deposit
    // of 1,500,000 JPY (= SGD 12,586.006 -> rounds to SGD 12,586.01) => total SGD 385,806.902 (SGD 385,806.90).
    let tickers: Vec<String> = (1..=22).map(|i| format!("SYN{i:02}")).collect();
    // 22 positions, each valued in SGD via manual price in SGD = 1.00 SGD/unit so exact cents hold.
    // Total source SGD = 373,220.896: 21 * 17,000.00 = 357,000.00 + 16,220.896 = 373,220.896.
    let mut acct1_pos = Vec::new();
    let mut acct2_pos = Vec::new();
    let mut acct3_pos = Vec::new();
    let mut snap_pos = Vec::new();

    for (idx, tk) in tickers.iter().enumerate() {
        let total_qty = if idx == 21 { 16_220.896 } else { 17_000.0 };
        let mk = |pid: &str, acct: &str, qty: f64| {
            json!({
                "position_id": pid,
                "instrument_id": format!("inst_{tk}"),
                "instrument_name": format!("Synthetic {tk}"),
                "ticker": tk,
                "asset_class": "sg_equity",
                "input_mode": "shares",
                "quantity": qty,
                "unit_multiplier": 1.0,
                "currency": "SGD",
                "manual_price": 1.0,
                "valuation_method": "manual_price",
                "account": acct,
                "owner_label": "Household"
            })
        };
        if idx < 10 {
            // Split across all 3 accounts so matching against any single account would fail!
            acct1_pos.push(mk(&format!("a1_{tk}"), "Acct-JP-A", total_qty * 0.5));
            acct2_pos.push(mk(&format!("a2_{tk}"), "Acct-JP-B", total_qty * 0.3));
            acct3_pos.push(mk(&format!("a3_{tk}"), "Acct-SG-1", total_qty * 0.2));
        } else if idx < 16 {
            acct1_pos.push(mk(&format!("a1_{tk}"), "Acct-JP-A", total_qty));
        } else {
            acct3_pos.push(mk(&format!("a3_{tk}"), "Acct-SG-1", total_qty));
        }
        snap_pos.push(mk(&format!("snap_{tk}"), "Consolidated", total_qty));
    }
    // Add the 1 unique JPY cash deposit: 1,500,000 JPY * (1.2586006 / 150.0) = SGD 12,586.006
    snap_pos.push(json!({
        "position_id": "snap_jpy_cash",
        "instrument_name": "Standalone JPY Deposit",
        "ticker": "CASH-JPY",
        "asset_class": "cash",
        "input_mode": "monetary_balance",
        "quantity": 1_500_000.0,
        "unit_multiplier": 1.0,
        "currency": "JPY",
        "valuation_method": "cash_par",
        "account": "JP-Bank",
        "owner_label": "Household"
    }));

    for (name, role, pos) in [
        ("Acct-JP-A", "source_account", acct1_pos),
        ("Acct-JP-B", "source_account", acct2_pos),
        ("Acct-SG-1", "source_account", acct3_pos),
        ("Consolidated Snapshot", "source_account", snap_pos),
    ] {
        let (st, created) = h
            .api(
                Method::POST,
                "/api/portfolios",
                Some(&cookie),
                Some(json!({
                    "name": name,
                    "holdings_mode": "shares",
                    "reporting_currency": "SGD",
                    "portfolio_role": role,
                    "positions": pos
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "create {name} failed: {created}");
    }

    // 1. Dry-run migration preview: MUST reconcile 22 matches + 1 unique JPY deposit and exact SGD NAV!
    let (st_dry, dry) = h
        .api(
            Method::POST,
            "/api/wealth/migration/preview",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_dry, StatusCode::OK, "dry_run failed: {dry}");
    assert_eq!(
        dry["duplicate_positions_detected"].as_u64(),
        Some(22),
        "{dry}"
    );
    assert_eq!(
        dry["unique_snapshot_positions_preserved"].as_u64(),
        Some(1),
        "{dry}"
    );
    assert!(
        dry.get("uncertain_rows")
            .and_then(|v| v.as_array())
            .is_none_or(|a| a.is_empty()),
        "Clean 22+1 fixture must have zero uncertain rows: {dry}"
    );
    let src_nav = dry["source_nav_reporting"]
        .as_f64()
        .expect("source_nav_reporting");
    let uniq_nav = dry["unique_snapshot_nav_reporting"]
        .as_f64()
        .expect("unique_snapshot_nav_reporting");
    let after_nav = dry["after_reconciled_nav_reporting"]
        .as_f64()
        .expect("after_reconciled_nav_reporting");
    let before_naive = dry["before_naive_nav_reporting"]
        .as_f64()
        .expect("before_naive_nav_reporting");
    assert!((src_nav - 373_220.90).abs() < 0.02, "src_nav={src_nav}");
    assert!((uniq_nav - 12_586.01).abs() < 0.02, "uniq_nav={uniq_nav}");
    assert!(
        (after_nav - 385_806.90).abs() < 0.02,
        "after_nav={after_nav}"
    );
    assert!(
        (before_naive - (2.0 * src_nav + uniq_nav)).abs() < 0.05,
        "before_naive={before_naive} vs expected {}",
        2.0 * src_nav + uniq_nav
    );

    // 2. Apply migration, verify idempotency on second dry-run, then rollback cleanly.
    let (st_apply, applied) = h
        .api(
            Method::POST,
            "/api/wealth/migration/apply",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_apply, StatusCode::OK, "apply failed: {applied}");
    let backup_id = applied["backup_id"]
        .as_str()
        .expect("backup_id must be returned")
        .to_string();

    let (st_again, again) = h
        .api(
            Method::POST,
            "/api/wealth/migration/preview",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_again, StatusCode::OK);
    assert_eq!(
        again["already_clean"].as_bool(),
        Some(true),
        "Migration must be idempotent: {again}"
    );

    let (st_rb, rb) = h
        .api(
            Method::POST,
            "/api/wealth/migration/revert",
            Some(&cookie),
            Some(json!({ "backup_id": backup_id })),
        )
        .await;
    assert_eq!(st_rb, StatusCode::OK, "rollback failed: {rb}");

    // 3. Ambiguous overlap test: perturb SYN01 quantity in the snapshot so it matches NEITHER any
    // single account NOR the 3-account aggregate -> MUST be surfaced in `uncertain_rows`!
    let (_, list_pfs) = h
        .api(Method::GET, "/api/portfolios", Some(&cookie), None)
        .await;
    let snap_pf = list_pfs
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Consolidated Snapshot")
        .unwrap()
        .clone();
    let snap_id = snap_pf["id"].as_str().unwrap().to_string();
    let mut perturbed = snap_pf["positions"].as_array().unwrap().clone();
    perturbed[0]["quantity"] = json!(17_555.0);
    let (st_upd, upd) = h
        .api(
            Method::PUT,
            &format!("/api/portfolios/{snap_id}"),
            Some(&cookie),
            Some(json!({
                "name": "Consolidated Snapshot",
                "holdings_mode": "shares",
                "reporting_currency": "SGD",
                "positions": perturbed
            })),
        )
        .await;
    assert_eq!(st_upd, StatusCode::OK, "perturb update failed: {upd}");

    let (st_unc, unc) = h
        .api(
            Method::POST,
            "/api/wealth/migration/preview",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_unc, StatusCode::OK);
    let uncertain = unc["uncertain_rows"]
        .as_array()
        .expect("uncertain_rows array");
    assert!(
        !uncertain.is_empty(),
        "Ambiguous mismatched quantity MUST appear in uncertain_rows for explicit review: {unc}"
    );
}

#[tokio::test]
async fn phase73_blocker_d2_factor_group_fx_private_resource_auth_and_dated_snapshots() {
    let h = ParityHarness::new(false);
    let cookie = h.unlock_admin_cookie().await;

    // 1. MCP list_factors_and_samples(group="fx") -> DXY & USDJPY; invalid group -> explicit error.
    let token_full = h
        .mint_oauth_token("portfolio:read portfolio:write market:read analytics:run")
        .await;
    let (_, fx_res) = h
        .mcp_call(
            Some(&token_full),
            "tools/call",
            json!({
                "name": "list_factors_and_samples",
                "arguments": { "group": "fx" }
            }),
        )
        .await;
    let fx_text = fx_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        fx_text.contains("DXY") && fx_text.contains("USDJPY"),
        "group='fx' must return DXY & USDJPY: {fx_text}"
    );

    let (_, bad_res) = h
        .mcp_call(
            Some(&token_full),
            "tools/call",
            json!({
                "name": "list_factors_and_samples",
                "arguments": { "group": "nonexistent_group" }
            }),
        )
        .await;
    assert_eq!(
        bad_res["result"]["isError"].as_bool(),
        Some(true),
        "Unsupported group filter must fail explicitly: {bad_res}"
    );
    let bad_text = bad_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        bad_text.contains("fx") && bad_text.contains("macro"),
        "Error must list supported groups: {bad_text}"
    );

    // 2. Private `nami://portfolios` resource requires `portfolio:read` scope.
    let token_market_only = h.mint_oauth_token("market:read").await;
    let (_, res_denied) = h
        .mcp_call(
            Some(&token_market_only),
            "resources/read",
            json!({ "uri": "nami://portfolios" }),
        )
        .await;
    assert!(
        res_denied.get("error").is_some(),
        "Token without portfolio:read must be denied on nami://portfolios: {res_denied}"
    );
    let (_, res_allowed) = h
        .mcp_call(
            Some(&token_full),
            "resources/read",
            json!({ "uri": "nami://portfolios" }),
        )
        .await;
    assert!(
        res_allowed["result"]["contents"].is_array(),
        "Token with portfolio:read must succeed on nami://portfolios: {res_allowed}"
    );

    // 3. Dated share-based portfolio snapshots with prices, FX & cash flows feed performance history.
    let (st_pf, pf) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Snapshot Performance Book",
                "holdings_mode": "shares",
                "reporting_currency": "USD",
                "position_quantities": { "NVDA": 100.0, "AAPL": 50.0 }
            })),
        )
        .await;
    assert_eq!(st_pf, StatusCode::OK, "create pf failed: {pf}");
    let pid = pf["id"].as_str().unwrap().to_string();

    let d1 = latest_market_date() - ChronoDuration::days(30);
    let d2 = latest_market_date() - ChronoDuration::days(7);
    let (st_s1, s1) = h
        .api(
            Method::POST,
            &format!("/api/portfolios/{pid}/snapshots"),
            Some(&cookie),
            Some(json!({
                "as_of_date": d1.format("%Y-%m-%d").to_string(),
                "holdings_mode": "shares",
                "position_quantities": { "NVDA": 80.0, "AAPL": 50.0 },
                "reporting_currency": "USD",
                "nav": 20_000.0,
                "mark_prices": { "NVDA": 120.0, "AAPL": 208.0 },
                "fx_rates": { "USD": 1.0 },
                "notes": "Month-start share snapshot"
            })),
        )
        .await;
    assert_eq!(st_s1, StatusCode::OK, "snap1 failed: {s1}");
    assert_eq!(s1["nav"].as_f64(), Some(20_000.0));

    let (st_s2, s2) = h
        .api(
            Method::POST,
            &format!("/api/portfolios/{pid}/snapshots"),
            Some(&cookie),
            Some(json!({
                "as_of_date": d2.format("%Y-%m-%d").to_string(),
                "holdings_mode": "shares",
                "position_quantities": { "NVDA": 100.0, "AAPL": 50.0 },
                "reporting_currency": "USD",
                "nav": 25_000.0,
                "mark_prices": { "NVDA": 135.0, "AAPL": 230.0 },
                "fx_rates": { "USD": 1.0 },
                "cash_flows": [{
                    "date": d2.format("%Y-%m-%d").to_string(),
                    "kind": "deposit",
                    "amount": 2_500.0,
                    "currency": "USD",
                    "notes": "Fresh deposit"
                }],
                "notes": "Post-deposit share snapshot"
            })),
        )
        .await;
    assert_eq!(st_s2, StatusCode::OK, "snap2 failed: {s2}");
    assert_eq!(s2["cash_flows"].as_array().map(|a| a.len()), Some(1));

    let (st_perf, perf) = h
        .api(
            Method::POST,
            "/api/performance",
            Some(&cookie),
            Some(json!({ "portfolio_id": pid, "reporting_currency": "USD" })),
        )
        .await;
    assert_eq!(st_perf, StatusCode::OK, "perf failed: {perf}");
    assert!(
        perf["nav_history"].as_array().is_some_and(|a| a.len() >= 2),
        "Dated share snapshots must populate nav_history without fabricating holdings: {perf}"
    );
    assert!(
        perf["net_external_cashflows"].as_f64().unwrap_or(0.0) >= 2_499.0,
        "Snapshot-recorded deposit cash flow must flow into performance net_external_cashflows: {perf}"
    );
}
