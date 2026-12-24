//! Comprehensive end-to-end integration tests for the admin-only multi-asset
//! wealth platform, MTM valuation, portfolio groups, dynamic tags, performance,
//! risk analytics, executable-share optimization, what-if, reconciliation,
//! TOTP MFA, granular OAuth scopes, and 100% HTTP <-> MCP calculation parity.
//!
//! Strictly synthetic data only — never references production IDs or holdings.

use std::path::PathBuf;
use std::sync::Arc;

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
use nami_core::security::compute_totp_code;
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    UsageTokens,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{ScenarioEngineDeps, ScenarioSingleFlight};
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
        let dir = std::env::temp_dir().join(format!("nami-wealth-it-{}", Uuid::new_v4()));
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

struct SyntheticMarket;

impl SyntheticMarket {
    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "NVDA" => 120.0,
            "AAPL" => 200.0,
            "MSFT" => 400.0,
            "7203.T" => 3000.0,
            "D05.SI" => 40.0,
            "0700.HK" => 400.0,
            "BTC-USD" => 65000.0,
            "ETH-USD" => 3200.0,
            "ACWI" | "VT" => 115.0,
            "SPY" | "VOO" => 520.0,
            "BND" | "SHY" => 80.0,
            "EWJ" => 70.0,
            "GLD" => 220.0,
            "^VIX" => 18.0,
            "^VIX3M" => 20.0,
            "^TNX" => 4.2,
            "USDJPY=X" => 150.0,
            "USDSGD=X" => 1.35,
            "USDHKD=X" => 7.80,
            "EURUSD=X" => 1.08,
            "GBPUSD=X" => 1.27,
            "USDCAD=X" => 1.36,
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

    fn weekly_ret(ticker: &str, step: usize) -> f64 {
        let common_u = Self::splitmix(((step as u64) + 1).wrapping_mul(0x9E3779B97F4A7C15));
        let common_r = (common_u - 0.5) * 0.04;
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(0xBF58476D1CE4E5B9)),
        );
        let idio_r = (idio_u - 0.5) * 0.03;
        match ticker {
            "SPY" => common_r + 0.05 * idio_r,
            "NVDA" | "XLK" => 1.35 * common_r + 0.55 * idio_r,
            "SHY" | "BND" => -0.05 * common_r + 0.04 * idio_r,
            "^VIX" => -2.0 * common_r + 0.35 * idio_r,
            "^VIX3M" => -1.5 * common_r + 0.3 * idio_r,
            _ => 0.7 * common_r + 0.65 * idio_r,
        }
    }
}

#[async_trait]
impl MarketDataProvider for SyntheticMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        let n_weeks = lookback_weeks.unwrap_or(110).max(80);
        let anchor_end = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let offset = anchor_end.weekday().num_days_from_monday() as i64;
        let last_monday = anchor_end - ChronoDuration::days(offset);
        let first_monday = match start {
            Some(s) => {
                let s_off = s.weekday().num_days_from_monday() as i64;
                (s - ChronoDuration::days(s_off))
                    .min(last_monday - ChronoDuration::weeks(n_weeks as i64 - 1))
            }
            None => last_monday - ChronoDuration::weeks(n_weeks as i64 - 1),
        };
        let mut dates = Vec::new();
        let mut cur = first_monday;
        while cur <= last_monday {
            dates.push(cur);
            cur += ChronoDuration::weeks(1);
        }
        let mut rows = vec![vec![0.0; tickers.len()]; dates.len()];
        for (ci, t) in tickers.iter().enumerate() {
            let mut px = Self::base_price(t);
            for (ri, row) in rows.iter_mut().enumerate() {
                px *= (1.0 + Self::weekly_ret(t, ri)).max(0.2);
                row[ci] = px;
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
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        let d2 = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let d1 = match start {
            Some(s) if s < d2 => s,
            _ => d2 - ChronoDuration::days(1),
        };
        let is_historical_event = d2 < latest_market_date() - ChronoDuration::days(14);
        let mut r1 = Vec::with_capacity(tickers.len());
        let mut r2 = Vec::with_capacity(tickers.len());
        for t in tickers {
            let p = Self::base_price(t);
            if is_historical_event {
                let shock = match t.as_str() {
                    "^VIX" | "^VIX3M" => 0.45,
                    "SHY" | "GLD" => 0.02,
                    "^TNX" => -0.10,
                    _ => -0.15,
                };
                r1.push(p);
                r2.push(p * (1.0 + shock));
            } else {
                // Deterministic 2% daily move on NVDA, 1% on 7203.T, flat on FX for exact math checks.
                let prev = match t.as_str() {
                    "NVDA" => p / 1.02,
                    "7203.T" => p / 1.01,
                    _ => p,
                };
                r1.push(prev);
                r2.push(p);
            }
        }
        Ok(TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: tickers.to_vec(),
            rows: vec![r1, r2],
        })
    }
}

struct DummyGemini;

#[async_trait]
impl GeminiTransport for DummyGemini {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        Ok(GenerateContentResponse {
            text: Some("Synthetic narrative".to_string()),
            usage: UsageTokens::default(),
            grounding_chunks: Vec::new(),
            ..Default::default()
        })
    }
    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

struct WealthHarness {
    app: Router,
    passcode: String,
    _spa: TempSpa,
}

impl WealthHarness {
    fn new(totp_secret: Option<String>, mcp_bearer: Option<String>) -> Self {
        let config = Config {
            public_base_url: Some("https://nami.example".to_string()),
            admin_totp_secret: totp_secret,
            mcp_api_key: mcp_bearer,
            ..Config::default()
        };
        let passcode = "wealth-test-passcode".to_string();
        let store = Arc::new(InMemoryFirestoreStore::new());
        let market = Arc::new(SyntheticMarket);
        let gemini = Arc::new(DummyGemini);
        let warm_cache = Arc::new(WarmCache::with_stores(None, None));
        let deps = Arc::new(ScenarioEngineDeps {
            config: config.clone(),
            market: market.clone(),
            warm_cache,
            scenario_cache: Arc::new(InMemoryCache::new()),
            decomposition_cache: Arc::new(InMemoryCache::new()),
            single_flight: Arc::new(ScenarioSingleFlight::new()),
        });
        let gcs_bucket_ping: GcsPingFn = Arc::new(|| Box::pin(async { Ok(()) }));
        let metrics_fetcher: MetricsFetcherFn = Arc::new(|_d| Box::pin(async { Ok(Vec::new()) }));
        let spa = TempSpa::new();
        let state = AppState {
            config,
            deps,
            store,
            gemini_transport: gemini,
            auth_provider: None,
            gcs_bucket_ping,
            http_client: reqwest::Client::new(),
            llm_limiter: Arc::new(InMemoryRateLimiter::with_disabled(
                RateLimitSpec::parse("100/minute").unwrap(),
                true,
            )),
            unlock_limiter: Arc::new(InMemoryRateLimiter::with_disabled(
                RateLimitSpec::parse("100/minute").unwrap(),
                true,
            )),
            interest_limiter: Arc::new(InMemoryRateLimiter::with_disabled(
                RateLimitSpec::parse("100/minute").unwrap(),
                true,
            )),
            passcode_override: Some(passcode.clone()),
            spa_config: SpaConfig::new(spa.0.clone()),
            docs_dir: None,
            metrics_fetcher,
            predictive_refresh_sf: Arc::new(nami_llm::PredictiveRefreshSingleFlight::new()),
            predictive_jobs: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
            analysis_run_reviews: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        };
        Self {
            app: build_router(state),
            passcode,
            _spa: spa,
        }
    }

    async fn send(&self, req: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn req_json(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        cookie: Option<&str>,
    ) -> Response<Body> {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        let req = match body {
            Some(v) => b
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        self.send(req).await
    }

    async fn unlock(&self, totp: Option<&str>) -> String {
        let mut payload = json!({ "passcode": self.passcode });
        if let Some(code) = totp {
            payload["totp_code"] = json!(code);
        }
        let resp = self
            .req_json(Method::POST, "/api/auth/unlock", Some(payload), None)
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn mcp_call(&self, bearer: &str, payload: Value) -> Value {
        let resp = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/mcp")
                    .header(CONTENT_TYPE, "application/json")
                    .header(AUTHORIZATION, format!("Bearer {bearer}"))
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn body_json(resp: Response<Body>) -> Value {
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn visitor_is_strictly_locked_out_of_every_wealth_endpoint() {
    let h = WealthHarness::new(None, None);

    // Every new wealth endpoint MUST return 403 Forbidden for unauthenticated visitors.
    let checks: Vec<(Method, &str, Option<Value>)> = vec![
        (Method::GET, "/api/groups", None),
        (
            Method::POST,
            "/api/groups",
            Some(json!({ "name": "Test", "kind": "static" })),
        ),
        (Method::GET, "/api/tags", None),
        (
            Method::POST,
            "/api/tags/analyze",
            Some(json!({ "selector": {} })),
        ),
        (
            Method::POST,
            "/api/valuation/mtm",
            Some(json!({ "selector": {} })),
        ),
        (Method::GET, "/api/instruments", None),
        (Method::GET, "/api/transactions", None),
        (
            Method::POST,
            "/api/performance",
            Some(json!({ "selector": {} })),
        ),
        (
            Method::POST,
            "/api/risk/analytics",
            Some(json!({ "selector": {} })),
        ),
        (
            Method::POST,
            "/api/stress/reverse",
            Some(json!({ "selector": {}, "target_loss_pct": 0.15 })),
        ),
        (
            Method::POST,
            "/api/stress/matrix",
            Some(json!({ "selectors": [] })),
        ),
        (Method::GET, "/api/optimizations", None),
        (
            Method::POST,
            "/api/what-if/simulate",
            Some(json!({ "selector": {}, "actions": [] })),
        ),
        (Method::GET, "/api/what-if", None),
        (
            Method::POST,
            "/api/reconcile",
            Some(
                json!({ "portfolio_id": "x", "format": "csv", "raw_text": "ticker,quantity\nAAPL,10" }),
            ),
        ),
        (
            Method::POST,
            "/api/reports/household",
            Some(json!({ "selector": {} })),
        ),
        // Visitors must also be blocked from passing group_id on horizon / scenario endpoints.
        (
            Method::POST,
            "/api/factors/complete-horizon-path",
            Some(json!({
                "group_id": "grp_1",
                "checkpoints": [{"label": "1M", "horizon_weeks": 4.0, "macro_anchors": {"SPY": -0.05}}]
            })),
        ),
    ];

    for (method, path, payload) in checks {
        let resp = h.req_json(method.clone(), path, payload, None).await;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "Visitor should be blocked with 403 on {method} {path}"
        );
    }
}

#[tokio::test]
async fn totp_mfa_and_granular_oauth_scopes_enforce_boundaries() {
    // RFC 4648 Base32 secret ("12345678901234567890")
    let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_string();
    let h = WealthHarness::new(Some(secret.clone()), None);

    // /api/access advertises mfa_required=true without exposing secrets.
    let acc = body_json(h.req_json(Method::GET, "/api/access", None, None).await).await;
    assert_eq!(acc["mfa_required"], true);
    assert_eq!(acc["access_mode"], "visitor");

    // Passcode without TOTP fails with 401.
    let bad = h
        .req_json(
            Method::POST,
            "/api/auth/unlock",
            Some(json!({ "passcode": h.passcode })),
            None,
        )
        .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    // Valid TOTP unlocks admin (and replaying the same TOTP step must be rejected).
    let now_unix = chrono::Utc::now().timestamp() as u64;
    let valid_code = compute_totp_code(b"12345678901234567890", now_unix, 30).unwrap();
    let cookie = h.unlock(Some(&valid_code)).await;
    assert!(cookie.starts_with("nami_admin="));
    let replay = h
        .req_json(
            Method::POST,
            "/api/auth/unlock",
            Some(json!({ "passcode": h.passcode, "totp_code": valid_code })),
            None,
        )
        .await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let next_step_code = compute_totp_code(b"12345678901234567890", now_unix + 30, 30).unwrap();

    // OAuth metadata advertises both legacy nami:admin and granular scopes.
    let meta = body_json(
        h.req_json(
            Method::GET,
            "/.well-known/oauth-authorization-server",
            None,
            None,
        )
        .await,
    )
    .await;
    let scopes: Vec<&str> = meta["scopes_supported"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(scopes.contains(&"nami:admin"));
    assert!(scopes.contains(&"portfolio:read"));
    assert!(scopes.contains(&"optimize:run"));

    // End-to-end OAuth 2.1 + PKCE + DCR + TOTP consent with narrow scope `portfolio:read`.
    let reg = body_json(
        h.req_json(
            Method::POST,
            "/oauth/register",
            Some(json!({
                "client_name": "ReadOnly Scope Tester",
                "redirect_uris": ["https://client.example/cb"],
                "token_endpoint_auth_method": "none"
            })),
            None,
        )
        .await,
    )
    .await;
    let client_id = reg["client_id"].as_str().unwrap().to_string();
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk-wealth-scope-check";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let consent = h
        .send(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&code_challenge={challenge}&code_challenge_method=S256&state=s1&scope=portfolio%3Aread&resource=https%3A%2F%2Fnami.example%2Fmcp"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(consent.status(), StatusCode::OK);
    let csrf_cookie = consent
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html = String::from_utf8(
        to_bytes(consent.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let needle = "name=\"csrf_token\" value=\"";
    let start = html.find(needle).unwrap() + needle.len();
    let csrf_token = &html[start..start + html[start..].find('"').unwrap()];
    let form = format!(
        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&code_challenge={challenge}&code_challenge_method=S256&state=s1&scope=portfolio%3Aread&resource=https%3A%2F%2Fnami.example%2Fmcp&csrf_token={csrf_token}&passcode={}&totp_code={next_step_code}&decision=approve",
        h.passcode
    );
    let approve = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(COOKIE, &csrf_cookie)
                .body(Body::from(form))
                .unwrap(),
        )
        .await;
    assert_eq!(approve.status(), StatusCode::FOUND);
    let loc = approve.headers().get(LOCATION).unwrap().to_str().unwrap();
    let code = loc
        .split('?')
        .nth(1)
        .unwrap()
        .split('&')
        .find_map(|p| p.strip_prefix("code="))
        .unwrap()
        .to_string();
    let tok = body_json(
        h.req_json(
            Method::POST,
            "/oauth/token",
            Some(json!({
                "grant_type": "authorization_code",
                "code": code,
                "code_verifier": verifier,
                "client_id": client_id,
                "redirect_uri": "https://client.example/cb",
                "resource": "https://nami.example/mcp"
            })),
            None,
        )
        .await,
    )
    .await;
    let read_token = tok["access_token"].as_str().unwrap().to_string();
    assert_eq!(tok["scope"], "portfolio:read");

    let ok_list = h
        .mcp_call(
            &read_token,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "list_portfolios", "arguments": {} }
            }),
        )
        .await;
    assert_eq!(ok_list["result"]["isError"], false);

    let denied_write = h
        .mcp_call(
            &read_token,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "create_portfolio",
                    "arguments": { "name": "Blocked", "holdings": { "SPY": 1.0 } }
                }
            }),
        )
        .await;
    assert_eq!(denied_write["result"]["isError"], true);
    assert!(denied_write["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Insufficient OAuth scope"));
}

#[tokio::test]
async fn end_to_end_multi_asset_mtm_groups_tags_optimization_shares_and_mcp_parity() {
    let bearer = "wealth-mcp-admin-secret".to_string();
    let h = WealthHarness::new(None, Some(bearer.clone()));
    let cookie = h.unlock(None).await;

    // 1. Create Portfolio A (US + JP 10,000-unit fund + Manual Pension + JPY Cash + Liability)
    let p_a = body_json(
        h.req_json(
            Method::POST,
            "/api/portfolios",
            Some(json!({
                "name": "Synthetic-Acct-A",
                "description": "Mixed multi-asset synthetic book",
                "holdings_mode": "shares",
                "benchmark": "SPY",
                "reporting_currency": "JPY",
                "owner_label": "Personal",
                "account": "Rakuten",
                "tax_wrapper": "NISA",
                "tags": ["account:Rakuten"]
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let p_a_id = p_a["id"].as_str().unwrap().to_string();

    // Replace/add rich mixed positions: NVDA (100 shares NISA), JP Mutual Fund (1,000,000 units @ 25,000 JPY / 10,000),
    // Pension manual valuation (5,000,000 JPY), JPY cash (1,000,000 JPY), USD cash (5,000 USD), Margin Liability (-500,000 JPY).
    let bulk_resp = h
        .req_json(
            Method::POST,
            &format!("/api/portfolios/saved/{p_a_id}/positions/bulk"),
            Some(json!({
                "positions": [
                    {
                        "position_id": "pos_nvda_nisa",
                        "instrument_name": "NVIDIA Corp",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "avg_acquisition_price": 100.0,
                        "account": "Rakuten NISA",
                        "owner_label": "Personal",
                        "tax_wrapper": "NISA",
                        "tags": ["AI", "Semiconductors", "Core"],
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "pos_rakuten_ac",
                        "instrument_id": "rakuten-plus-all-country",
                        "instrument_name": "Rakuten Plus All Country",
                        "ticker": "RAKUTEN-AC",
                        "asset_class": "jp_mutual_fund",
                        "input_mode": "fund_units",
                        "quantity": 1000000.0,
                        "unit_multiplier": 0.0001,
                        "currency": "JPY",
                        "manual_price": 25000.0,
                        "original_investment_amount": 2000000.0,
                        "account": "Rakuten NISA",
                        "owner_label": "Personal",
                        "tax_wrapper": "NISA",
                        "tags": ["Core"],
                        "valuation_method": "manual_price"
                    },
                    {
                        "position_id": "pos_dc_pension",
                        "instrument_id": "dc-foreign-equity-index-open",
                        "instrument_name": "DC Foreign Equity Index Open",
                        "ticker": "DC-FOR-EQ",
                        "asset_class": "dc_pension",
                        "input_mode": "manual_valuation",
                        "quantity": 1.0,
                        "currency": "JPY",
                        "manual_market_value": 5000000.0,
                        "account": "DC Pension",
                        "owner_label": "Personal",
                        "tax_wrapper": "Retirement",
                        "tags": ["Retirement"],
                        "valuation_method": "manual_total"
                    },
                    {
                        "position_id": "pos_jpy_cash",
                        "instrument_name": "JPY Cash",
                        "ticker": "CASH-JPY",
                        "asset_class": "cash",
                        "input_mode": "monetary_balance",
                        "quantity": 1000000.0,
                        "currency": "JPY",
                        "account": "Bank JPY",
                        "owner_label": "Personal",
                        "tags": ["Cash"],
                        "valuation_method": "cash_par"
                    },
                    {
                        "position_id": "pos_usd_cash",
                        "instrument_name": "USD Cash",
                        "ticker": "CASH-USD",
                        "asset_class": "cash",
                        "input_mode": "monetary_balance",
                        "quantity": 5000.0,
                        "currency": "USD",
                        "account": "Bank USD",
                        "owner_label": "Personal",
                        "tags": ["Cash"],
                        "valuation_method": "cash_par"
                    }
                ]
            })),
            Some(&cookie),
        )
        .await;
    assert_eq!(bulk_resp.status(), StatusCode::OK);

    // 2. Create Portfolio B (Crypto BTC 0.1 + 7203.T 200 shares)
    let p_b = body_json(
        h.req_json(
            Method::POST,
            "/api/portfolios",
            Some(json!({
                "name": "Synthetic-Digital-JP",
                "holdings_mode": "shares",
                "position_quantities": { "BTC-USD": 0.1, "7203.T": 200.0 },
                "reporting_currency": "JPY",
                "owner_label": "Spouse",
                "tags": ["Tactical"]
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let p_b_id = p_b["id"].as_str().unwrap().to_string();

    // 3. Create Static Nested Groups (Child -> Parent Household) & verify dedup + cycle rejection.
    let child_grp = body_json(
        h.req_json(
            Method::POST,
            "/api/groups",
            Some(json!({
                "name": "Personal Sleeve",
                "kind": "static",
                "member_portfolio_ids": [p_a_id],
                "reporting_currency": "JPY"
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let child_grp_id = child_grp["id"].as_str().unwrap().to_string();

    // Household includes child_grp AND directly includes p_a_id again -> MUST deduplicate!
    let hh_grp = body_json(
        h.req_json(
            Method::POST,
            "/api/groups",
            Some(json!({
                "name": "Household Consolidated",
                "kind": "static",
                "member_portfolio_ids": [p_a_id, p_b_id],
                "member_group_ids": [child_grp_id],
                "reporting_currency": "JPY",
                "benchmark": "ACWI"
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let hh_grp_id = hh_grp["id"].as_str().unwrap().to_string();

    // Attempting to make child_grp depend on hh_grp MUST fail with 400 (cycle detection).
    let cycle_resp = h
        .req_json(
            Method::PUT,
            &format!("/api/groups/{child_grp_id}"),
            Some(json!({
                "name": "Personal Sleeve",
                "kind": "static",
                "member_portfolio_ids": [p_a_id],
                "member_group_ids": [hh_grp_id],
                "reporting_currency": "JPY"
            })),
            Some(&cookie),
        )
        .await;
    assert_eq!(cycle_resp.status(), StatusCode::BAD_REQUEST);

    // 4. Evaluate MTM via HTTP vs MCP and assert 100% numeric reconciliation & exact parity!
    // Expected JPY values at USDJPY = 150:
    //   NVDA: 100 * 120 * 150 = 1,800,000 JPY
    //   Rakuten AC: 1,000,000 * 25,000 * 0.0001 = 2,500,000 JPY
    //   DC Pension: 5,000,000 JPY
    //   JPY Cash: 1,000,000 JPY
    //   USD Cash: 5,000 * 150 = 750,000 JPY
    //   BTC-USD: 0.1 * 65,000 * 150 = 975,000 JPY
    //   7203.T: 200 * 3,000 = 600,000 JPY
    //   Total Consolidated Household NAV (deduped!) = 12,625,000 JPY
    let http_mtm = body_json(
        h.req_json(
            Method::POST,
            "/api/valuation/mtm",
            Some(json!({ "group_id": hh_grp_id, "reporting_currency": "JPY" })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let nav_jpy = http_mtm["nav"].as_f64().unwrap();
    assert!(
        (nav_jpy - 12_625_000.0).abs() < 1.0,
        "Expected exact deduped household NAV 12,625,000 JPY, got {nav_jpy}"
    );
    // Verify sum of position values equals NAV (no double counting).
    let pos_sum: f64 = http_mtm["positions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["reporting_market_value"].as_f64())
        .sum();
    assert!((pos_sum - nav_jpy).abs() < 1e-4);

    // Same query via MCP `get_mtm_valuation` MUST produce the exact same NAV down to the yen.
    let mcp_mtm = h
        .mcp_call(
            &bearer,
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "get_mtm_valuation",
                    "arguments": { "group_id": hh_grp_id, "reporting_currency": "JPY" }
                }
            }),
        )
        .await;
    assert_eq!(mcp_mtm["result"]["isError"], false);
    let mcp_nav_jpy = mcp_mtm["result"]["structuredContent"]["nav"]
        .as_f64()
        .unwrap();
    assert!(
        (mcp_nav_jpy - nav_jpy).abs() < 1e-6,
        "HTTP ({nav_jpy}) vs MCP ({mcp_nav_jpy}) MTM parity mismatch"
    );

    // 5. Dynamic Boolean tag group (AI AND NOT Retirement) + Overlapping vs Fractional tag analytics.
    let dyn_grp = body_json(
        h.req_json(
            Method::POST,
            "/api/groups",
            Some(json!({
                "name": "AI Non-Retirement",
                "kind": "dynamic",
                "dynamic_rule": {
                    "op": "and",
                    "clauses": [
                        { "op": "has_tag", "tag": "AI" },
                        { "op": "not", "clause": { "op": "has_tag", "tag": "Retirement" } }
                    ]
                },
                "reporting_currency": "JPY"
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let dyn_grp_id = dyn_grp["id"].as_str().unwrap().to_string();
    let dyn_val = body_json(
        h.req_json(
            Method::POST,
            "/api/valuation/mtm",
            Some(json!({ "group_id": dyn_grp_id, "reporting_currency": "JPY" })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    // Only NVDA matches -> 1,800,000 JPY.
    assert!((dyn_val["nav"].as_f64().unwrap() - 1_800_000.0).abs() < 1.0);

    // Overlapping tag analytics: NVDA has BOTH AI and Semiconductors -> overlapping sum exceeds unique NVDA value,
    // while consolidated_nav remains un-inflated.
    let overlap = body_json(
        h.req_json(
            Method::POST,
            "/api/tags/analyze",
            Some(json!({
                "selector": { "group_id": hh_grp_id, "reporting_currency": "JPY" },
                "mode": "overlapping_thematic"
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert!((overlap["consolidated_nav"].as_f64().unwrap() - 12_625_000.0).abs() < 1.0);
    assert!(overlap["explanation"].as_str().unwrap().contains("100%"));

    // 6. Executable-share optimization on Household Group via HTTP & MCP parity!
    // Enforce `owner_isolation: true` so Personal and Spouse accounts stay self-funded
    // (never netting Spouse buys against Personal sale proceeds).
    let opt_payload = json!({
        "group_id": hh_grp_id,
        "goal": "min_volatility",
        "book_mode": "long_only",
        "candidate_tickers": ["SHY", "GLD"],
        "reporting_currency": "JPY",
        "share_rounding_mode": "exchange_lot",
        "household_constraints": {
            "preserve_wrappers": ["NISA"],
            "owner_isolation": true
        }
    });
    let http_opt = body_json(
        h.req_json(
            Method::POST,
            "/api/portfolios/optimize",
            Some(opt_payload.clone()),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let plan = &http_opt["executable_plan"];
    assert!(
        plan.is_object(),
        "Expected executable_plan with exact shares; got response: {http_opt}"
    );
    let share_rows = plan["rows"].as_array().unwrap();
    assert!(!share_rows.is_empty());
    // Verify Japanese equity lot rounding: 7203.T delta/target shares must be multiples of 100!
    if let Some(toyota) = share_rows.iter().find(|r| r["ticker"] == "7203.T") {
        let lot = toyota["lot_size"].as_f64().unwrap();
        assert_eq!(lot, 100.0);
        let rounded = toyota["target_shares_rounded"].as_f64().unwrap();
        assert!((rounded % 100.0).abs() < 1e-6);
    }

    // MCP `optimize_portfolio` on the same group MUST return matching annualized vol & share plan.
    let mcp_opt = h
        .mcp_call(
            &bearer,
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "optimize_portfolio",
                    "arguments": {
                        "group_id": hh_grp_id,
                        "goal": "min_volatility",
                        "book_mode": "long_only",
                        "candidate_tickers": ["SHY", "GLD"],
                        "reporting_currency": "JPY",
                        "share_rounding_mode": "exchange_lot",
                        "household_constraints": { "preserve_wrappers": ["NISA"], "owner_isolation": true }
                    }
                }
            }),
        )
        .await;
    assert_eq!(mcp_opt["result"]["isError"], false);
    assert!(mcp_opt["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Executable Share Trade Sheet"));
    let http_vol = http_opt["optimized"]["annualized_vol"].as_f64().unwrap();
    let mcp_vol = mcp_opt["result"]["structuredContent"]["optimized"]["annualized_vol"]
        .as_f64()
        .unwrap();
    assert!((http_vol - mcp_vol).abs() < 1e-6);

    // Save optimization run and check live allocation drift.
    let saved_opt = body_json(
        h.req_json(
            Method::POST,
            "/api/optimizations",
            Some(json!({
                "name": "Q4 MinVol Proposal",
                "group_id": hh_grp_id,
                "response": http_opt
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let saved_opt_id = saved_opt["id"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "POST /api/optimizations failed: {saved_opt} | feasible={:?} trade_ready={:?} status={:?} conflicts={:?} rounding_diag={:?} funding={:?}",
                http_opt["feasible"],
                http_opt["trade_ready"],
                http_opt["feasibility_status"],
                http_opt["conflicting_constraints"],
                http_opt["executable_plan"]["rounding_diagnostics"],
                http_opt["executable_plan"]["account_funding_checks"]
            )
        })
        .to_string();
    let drift = body_json(
        h.req_json(
            Method::POST,
            &format!("/api/optimizations/{saved_opt_id}/drift"),
            Some(json!({ "rounding_mode": "integer" })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert!(
        drift["max_abs_drift"].as_f64().is_some(),
        "drift failed: {drift} | opt feasibility={:?} status={:?} conflicts={:?} rounding_diag={:?}",
        http_opt["feasibility_status"],
        http_opt["solver_status"],
        http_opt["conflicting_constraints"],
        http_opt["executable_plan"]["rounding_diagnostics"],
    );
    assert!(drift["max_abs_drift"].as_f64().unwrap().is_finite());

    // 7. Enhanced Risk Analytics + Reverse Stress + What-If + Reconciliation dry-run + Household Report.
    let risk = body_json(
        h.req_json(
            Method::POST,
            "/api/risk/analytics",
            Some(json!({ "group_id": hh_grp_id, "reporting_currency": "JPY" })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert!(risk["annualized_vol"].as_f64().unwrap() > 0.0);
    assert!(!risk["risk_vs_capital"].as_array().unwrap().is_empty());

    let rev = body_json(
        h.req_json(
            Method::POST,
            "/api/stress/reverse",
            Some(json!({
                "selector": { "group_id": hh_grp_id, "reporting_currency": "JPY" },
                "target_loss_pct": -0.12
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert!(rev["achieved_loss_pct"].as_f64().unwrap().abs() > 0.0);

    let whatif = body_json(
        h.req_json(
            Method::POST,
            "/api/what-if/simulate",
            Some(json!({
                "selector": { "group_id": hh_grp_id, "reporting_currency": "JPY" },
                "actions": [
                    { "type": "sell_shares", "ticker": "NVDA", "shares": 20.0 }
                ]
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    // Selling moves money into cash; it doesn't change what the household is worth.
    assert!(whatif["cash_delta"].as_f64().unwrap() > 1.0);
    assert!(whatif["nav_delta"].as_f64().unwrap().abs() < 1.0);

    // Reconciliation dry-run does not mutate actual positions.
    let rec_dry = body_json(
        h.req_json(
            Method::POST,
            "/api/reconcile",
            Some(json!({
                "portfolio_id": p_b_id,
                "provider": "csv",
                "raw_text": "ticker,quantity,currency\nBTC-USD,0.25,USD\n7203.T,200,JPY\nAAPL,15,USD",
                "dry_run": true
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(rec_dry["dry_run"], true);
    assert!(!rec_dry["diffs"].as_array().unwrap().is_empty());

    // Horizons on group hydrates live MTM portfolio_nav in reporting currency!
    let horizon = body_json(
        h.req_json(
            Method::POST,
            "/api/factors/complete-horizon-path",
            Some(json!({
                "group_id": hh_grp_id,
                "reporting_currency": "JPY",
                "checkpoints": [
                    { "label": "1M", "horizon_weeks": 4.0, "macro_anchors": { "SPY": -0.10, "VIX": 0.40 } }
                ]
            })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert!(
        (horizon["portfolio_nav"].as_f64().unwrap() - 12_625_000.0).abs() < 1.0,
        "Horizons must hydrate live MTM NAV for admin groups"
    );
    assert_eq!(horizon["reporting_currency"], "JPY");

    // Household report via HTTP and MCP match.
    let http_rep = body_json(
        h.req_json(
            Method::POST,
            "/api/reports/household",
            Some(json!({ "group_id": hh_grp_id, "reporting_currency": "JPY" })),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let mcp_rep = h
        .mcp_call(
            &bearer,
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "generate_portfolio_report",
                    "arguments": { "group_id": hh_grp_id, "reporting_currency": "JPY" }
                }
            }),
        )
        .await;
    assert_eq!(mcp_rep["result"]["isError"], false);
    assert!(
        (http_rep["valuation"]["nav"].as_f64().unwrap()
            - mcp_rep["result"]["structuredContent"]["valuation"]["nav"]
                .as_f64()
                .unwrap())
        .abs()
            < 1e-6
    );
}
