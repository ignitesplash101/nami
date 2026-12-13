//! End-to-end integration, security, HTTP <-> MCP parity, synthetic scenario A-F,
//! encrypted restart persistence, and 30Y x 10,000-path benchmark tests for
//! Admin-Only Nami Wealth Personal Financial Planning.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE, VARY,
};
use http::{Method, Request, Response, StatusCode};
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::personal_wealth::{
    EntityScope, EntityViewMode, HouseholdConfigRecord, MonteCarloConfig, PersonalWealthCollection,
    PersonalWealthStoredDoc, QuoteBasis, WealthAccountKind, WealthAccountRecord,
    WealthLiquidityTier, WealthPlanRecord, PERSONAL_WEALTH_SCHEMA_VERSION,
};
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    PersistenceStore,
};
use nami_data::{
    FieldCipher, FileBackedPersistenceStore, InMemoryCache, InMemoryFirestoreStore, WarmCache,
};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_math::personal_wealth::{
    compute_household_balance_sheet, run_long_horizon_monte_carlo, BalanceSheetInput,
};
use nami_server::build_router;
use nami_server::mcp_personal_wealth::PERSONAL_WEALTH_TOOL_NAMES;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::security::create_admin_token_with_exp;
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><html></html>").unwrap();
        Self(dir)
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct SyntheticMarket;
impl SyntheticMarket {
    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "ACME" | "SYNTH_EQ" => 50.0,
            "SPY" => 500.0,
            "NVDA" => 130.0,
            "ACWI" => 115.0,
            "SHY" => 82.0,
            "TLT" => 92.0,
            "GLD" => 240.0,
            "^VIX" => 17.5,
            "^VIX3M" => 19.5,
            "^TNX" => 4.25,
            "USDJPY=X" => 150.0,
            "USDSGD=X" => 150.0 / 110.0,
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
        x ^= x >> 31;
        (x as f64) / (u64::MAX as f64)
    }

    fn step_ret(ticker: &str, step: usize) -> f64 {
        let mkt_u = Self::splitmix(777_u64.wrapping_add((step as u64).wrapping_mul(131)));
        let mkt = (mkt_u - 0.5) * 0.045;
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(977).wrapping_add(19)),
        );
        let idio = (idio_u - 0.5) * 0.032;
        match ticker {
            "SHY" => 0.0005 + idio * 0.08,
            "TLT" => -0.25 * mkt + idio * 0.45,
            "GLD" => -0.15 * mkt + idio * 0.35,
            "USDJPY=X" => 0.20 * mkt + idio * 0.35,
            "USDSGD=X" | "USDHKD=X" | "EURUSD=X" | "GBPUSD=X" | "USDCAD=X" | "AUDUSD=X"
            | "USDCHF=X" => idio * 0.15,
            "^VIX" | "^VIX3M" => -2.2 * mkt + idio * 0.8,
            "^TNX" => 0.35 * mkt + idio * 0.4,
            "NVDA" | "SMH" => 1.55 * mkt + idio * 1.1,
            "XLK" => 1.25 * mkt + idio * 0.7,
            _ => 0.95 * mkt + idio * 0.65,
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
        let n_weeks = lookback_weeks.unwrap_or(160).max(80);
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
        let mut px: Vec<f64> = tickers.iter().map(|t| Self::base_price(t)).collect();
        let mut rows = Vec::with_capacity(dates.len());
        for (step, _) in dates.iter().enumerate() {
            if step > 0 {
                for (ci, t) in tickers.iter().enumerate() {
                    let r = Self::step_ret(t, step);
                    px[ci] = (px[ci] * (1.0 + r)).max(0.5);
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
        let d2 = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let is_historical_event_window =
            start.is_some() && d2 < latest_market_date() - ChronoDuration::days(60);
        if is_historical_event_window {
            let days = lookback_days.unwrap_or(20).max(10);
            let start_d = start.unwrap_or(d2 - ChronoDuration::days(days as i64));
            let mut dates = Vec::new();
            let mut cur = start_d;
            while cur <= d2 {
                if cur.weekday().num_days_from_monday() < 5 {
                    dates.push(cur);
                }
                cur += ChronoDuration::days(1);
            }
            if dates.is_empty() {
                dates.push(d2);
            }
            let n_dates = dates.len().max(1) as f64;
            let mut rows = Vec::with_capacity(dates.len());
            for (idx, d) in dates.iter().enumerate() {
                let frac = if dates.len() > 1 {
                    (idx as f64) / (n_dates - 1.0)
                } else {
                    0.0
                };
                let is_yen_window = d.year() == 2024 && d.month() == 8;
                let row = tickers
                    .iter()
                    .map(|tk| {
                        let base = Self::base_price(tk);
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
                            "EWJ" => {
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
                            "SHY" => 0.005,
                            "TLT" | "GLD" => 0.06,
                            "^VIX" | "^VIX3M" => 0.45,
                            "^TNX" => -0.10,
                            _ => -0.10,
                        };
                        (base * (1.0 + cum_shock * frac)).max(0.1)
                    })
                    .collect();
                rows.push(row);
            }
            return Ok(TimeSeriesMatrix {
                dates,
                columns: tickers.to_vec(),
                rows,
            });
        }
        let d1 = d2 - ChronoDuration::days(1);
        let r1 = tickers.iter().map(|t| Self::base_price(t)).collect();
        let r2 = tickers.iter().map(|t| Self::base_price(t)).collect();
        Ok(TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: tickers.to_vec(),
            rows: vec![r1, r2],
        })
    }
}

struct NoOpGemini;
#[async_trait]
impl GeminiTransport for NoOpGemini {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        Err(NamiError::Config(
            "Personal wealth planning must never invoke paid LLM calls.".to_string(),
        ))
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

struct PwHarness {
    app: Router,
    passcode: String,
    mcp_key: String,
    _spa: TempDirGuard,
}

impl PwHarness {
    fn with_store(mut config: Config, store: Arc<dyn PersistenceStore>) -> Self {
        config.public_base_url = Some("https://nami.example".to_string());
        let mcp_key = "pw-mcp-test-secret".to_string();
        config.mcp_api_key = Some(mcp_key.clone());
        let passcode = "pw-admin-test-passcode".to_string();
        let market: Arc<dyn MarketDataProvider> = Arc::new(SyntheticMarket);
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
        let spa = TempDirGuard::new("nami-pw-it");
        let state = AppState {
            config,
            deps,
            store,
            gemini_transport: Arc::new(NoOpGemini),
            auth_provider: None,
            gcs_bucket_ping,
            http_client: reqwest::Client::new(),
            llm_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
                max_requests: 500,
                window_secs: 60,
            })),
            unlock_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
                max_requests: 200,
                window_secs: 60,
            })),
            interest_limiter: Arc::new(InMemoryRateLimiter::new(RateLimitSpec {
                max_requests: 200,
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

    fn new(config: Config) -> Self {
        Self::with_store(config, Arc::new(InMemoryFirestoreStore::new()))
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, http::HeaderMap, Value, String) {
        let resp: Response<Body> = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 32 * 1024 * 1024).await.unwrap();
        let raw_text = String::from_utf8_lossy(&bytes).to_string();
        let val =
            serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(raw_text.clone()));
        (status, headers, val, raw_text)
    }

    async fn unlock_admin_cookie(&self) -> String {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/unlock")
            .header(CONTENT_TYPE, "application/json")
            .header(ORIGIN, "https://nami.example")
            .header(HOST, "nami.example")
            .body(Body::from(json!({ "passcode": self.passcode }).to_string()))
            .unwrap();
        let (st, headers, _, _) = self.send(req).await;
        assert_eq!(st, StatusCode::OK);
        let raw = headers.get(SET_COOKIE).unwrap().to_str().unwrap();
        raw.split(';').next().unwrap().to_string()
    }

    async fn api(
        &self,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, http::HeaderMap, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(ORIGIN, "https://nami.example")
            .header(HOST, "nami.example");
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
        let (st, headers, val, _) = self.send(req).await;
        (st, headers, val)
    }

    async fn api_raw(
        &self,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        raw_body: &str,
    ) -> (StatusCode, http::HeaderMap, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(ORIGIN, "https://nami.example")
            .header(HOST, "nami.example")
            .header(CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        let req = b.body(Body::from(raw_body.to_string())).unwrap();
        let (st, headers, val, _) = self.send(req).await;
        (st, headers, val)
    }

    async fn mcp(&self, bearer: Option<&str>, method: &str, params: Value) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(HOST, "nami.example")
            .header("x-forwarded-proto", "https")
            .header(CONTENT_TYPE, "application/json")
            .header("accept", "application/json");
        if let Some(tok) = bearer {
            b = b.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let req = b.body(Body::from(body.to_string())).unwrap();
        let (st, _, val, _) = self.send(req).await;
        (st, val)
    }

    async fn mcp_tool(&self, bearer: &str, name: &str, arguments: Value) -> (StatusCode, Value) {
        self.mcp(
            Some(bearer),
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await
    }

    /// Issue a real OAuth 2.1 PKCE S256 access token with exact requested scope(s).
    async fn mint_oauth_token(&self, scope: &str) -> (String, String) {
        let redirect_uri = "https://client.example/oauth/callback";
        let reg_req = Request::builder()
            .method(Method::POST)
            .uri("/oauth/register")
            .header(HOST, "nami.example")
            .header("x-forwarded-proto", "https")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "client_name": "Synthetic Wealth Test Client",
                    "redirect_uris": [redirect_uri],
                    "token_endpoint_auth_method": "none"
                })
                .to_string(),
            ))
            .unwrap();
        let (st_reg, _, reg_val, _) = self.send(reg_req).await;
        assert_eq!(st_reg, StatusCode::CREATED);
        let client_id = reg_val["client_id"].as_str().unwrap().to_string();

        let verifier = format!("pkce-verifier-{}-entropy-padding-999999", Uuid::new_v4());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let enc_scope = scope.replace(':', "%3A").replace(' ', "%20");
        let auth_uri = format!(
            "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&scope={enc_scope}&resource=https%3A%2F%2Fnami.example%2Fmcp"
        );
        let (st_get, headers_get, _, html) = self
            .send(
                Request::builder()
                    .method(Method::GET)
                    .uri(&auth_uri)
                    .header(HOST, "nami.example")
                    .header("x-forwarded-proto", "https")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(st_get, StatusCode::OK, "consent GET failed: {html}");
        let csrf_cookie = headers_get
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let csrf_token = extract_hidden_input(&html, "csrf_token");

        let (st_post, headers_post, _, _) = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/oauth/authorize")
                    .header(HOST, "nami.example")
                    .header("x-forwarded-proto", "https")
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(COOKIE, &csrf_cookie)
                    .body(Body::from(format!(
                        "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&scope={enc_scope}&resource=https%3A%2F%2Fnami.example%2Fmcp&csrf_token={csrf_token}&passcode={}&decision=approve",
                        self.passcode
                    )))
                    .unwrap(),
            )
            .await;
        assert_eq!(st_post, StatusCode::FOUND);
        let loc = headers_post.get(LOCATION).unwrap().to_str().unwrap();
        let code = query_param_from_url(loc, "code").unwrap();

        let (st_tok, _, tok_val, _) = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/oauth/token")
                    .header(HOST, "nami.example")
                    .header("x-forwarded-proto", "https")
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2Fnami.example%2Fmcp"
                    )))
                    .unwrap(),
            )
            .await;
        assert_eq!(st_tok, StatusCode::OK, "token exchange failed: {tok_val}");
        (
            tok_val["access_token"].as_str().unwrap().to_string(),
            client_id,
        )
    }
}

fn extract_hidden_input(html: &str, name: &str) -> String {
    let needle = format!("name=\"{name}\"");
    let pos = html.find(&needle).expect("hidden input name");
    let after = &html[pos..];
    let vpos = after.find("value=\"").expect("value attr") + 7;
    let rest = &after[vpos..];
    let vend = rest.find('"').expect("closing quote");
    rest[..vend].to_string()
}

fn query_param_from_url(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn approx_eq(a: f64, b: f64, tol: f64) {
    assert!(
        (a - b).abs() <= tol,
        "expected {a} ~= {b} (diff={}, tol={tol})",
        (a - b).abs()
    );
}

// ============================================================================
// 1. Flag Off by Default, Visitor Isolation, Existing Admin Unchanged
// ============================================================================

#[tokio::test]
async fn disabled_by_default_visitor_isolation_and_existing_admin_intact() {
    let cfg = Config::default();
    assert!(
        !cfg.personal_wealth_enabled,
        "PERSONAL_WEALTH_ENABLED must default to false"
    );
    let h = PwHarness::new(cfg);

    // Visitor /api/access exposes false
    let (st, _, acc_vis) = h.api(Method::GET, "/api/access", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(acc_vis["access_mode"], "visitor");
    assert_eq!(acc_vis["personal_wealth_enabled"], false);

    // Visitor hits endpoints with malformed JSON -> 403 BEFORE body parsing
    let (st_vis, _, _) = h
        .api_raw(
            Method::POST,
            "/api/personal-wealth/accounts",
            None,
            "{not valid json!!!",
        )
        .await;
    assert_eq!(st_vis, StatusCode::FORBIDDEN);
    let (st_vis_ov, _, _) = h
        .api(Method::GET, "/api/personal-wealth/overview", None, None)
        .await;
    assert_eq!(st_vis_ov, StatusCode::FORBIDDEN);

    // Admin with flag off -> /api/access reports personal_wealth_enabled=false
    let cookie = h.unlock_admin_cookie().await;
    let (st_acc, _, acc_adm) = h.api(Method::GET, "/api/access", Some(&cookie), None).await;
    assert_eq!(st_acc, StatusCode::OK);
    assert_eq!(acc_adm["access_mode"], "admin");
    assert_eq!(acc_adm["personal_wealth_enabled"], false);

    // Admin hitting Personal Wealth HTTP with flag off -> 404 feature_disabled
    for (method, path) in [
        (Method::GET, "/api/personal-wealth/overview"),
        (Method::GET, "/api/personal-wealth/balance-sheet"),
        (Method::POST, "/api/personal-wealth/accounts"),
        (Method::POST, "/api/personal-wealth/simulate"),
        (Method::GET, "/api/personal-wealth/export"),
    ] {
        let (st, headers, _) = h.api(method, path, Some(&cookie), None).await;
        assert_eq!(
            st,
            StatusCode::NOT_FOUND,
            "path {path} must return 404 when disabled"
        );
        assert_eq!(
            headers.get("x-error-code").and_then(|v| v.to_str().ok()),
            Some("feature_disabled")
        );
    }

    // MCP discovery hides all 20 tools, 4 resources, and 1 prompt when disabled
    let (st_list, list_val) = h.mcp(Some(&h.mcp_key), "tools/list", json!({})).await;
    assert_eq!(st_list, StatusCode::OK);
    let tool_names: HashSet<&str> = list_val["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tool_names.len(), 34);
    for pw_tool in PERSONAL_WEALTH_TOOL_NAMES {
        assert!(
            !tool_names.contains(pw_tool),
            "Disabled tool '{pw_tool}' leaked into tools/list"
        );
    }

    // Direct call by name to disabled tools is rejected
    for pw_tool in [
        "get_net_worth",
        "import_wealth_snapshot",
        "simulate_wealth_paths",
        "export_wealth_report",
    ] {
        let (st_call, call_val) = h.mcp_tool(&h.mcp_key, pw_tool, json!({})).await;
        assert_eq!(st_call, StatusCode::OK);
        assert_eq!(
            call_val["result"]["isError"], true,
            "Disabled tool '{pw_tool}' must fail when called directly"
        );
        let msg = call_val["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            msg.contains("feature_disabled") || msg.contains("disabled"),
            "Expected disabled message for '{pw_tool}', got: {msg}"
        );
    }

    // Resources & prompts hidden and rejected when disabled
    let (_, res_list) = h.mcp(Some(&h.mcp_key), "resources/list", json!({})).await;
    let uris: Vec<&str> = res_list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert!(!uris.iter().any(|u| u.starts_with("nami://wealth/")));

    let (_, res_read) = h
        .mcp(
            Some(&h.mcp_key),
            "resources/read",
            json!({ "uri": "nami://wealth/overview" }),
        )
        .await;
    assert!(res_read["error"].is_object());

    let (_, pr_list) = h.mcp(Some(&h.mcp_key), "prompts/list", json!({})).await;
    let pnames: Vec<&str> = pr_list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(!pnames.contains(&"household_wealth_review"));

    let (_, pr_get) = h
        .mcp(
            Some(&h.mcp_key),
            "prompts/get",
            json!({ "name": "household_wealth_review" }),
        )
        .await;
    assert!(pr_get["error"].is_object());

    // Existing admin portfolio capabilities remain completely functional with switch off
    let (st_p, _, created_p) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Existing Core Book",
                "holdings": { "SPY": 0.6, "SHY": 0.4 }
            })),
        )
        .await;
    assert_eq!(st_p, StatusCode::OK);
    assert_eq!(created_p["name"], "Existing Core Book");

    let (st_lp, lp_val) = h
        .mcp_tool(
            &h.mcp_key,
            "list_portfolios",
            json!({ "include_samples": false }),
        )
        .await;
    assert_eq!(st_lp, StatusCode::OK);
    assert_eq!(lp_val["result"]["isError"], false);
}

// ============================================================================
// 2. Permissions, OAuth 2.1 Granular Scopes, Revocation, Household Isolation,
//    CSRF, No-Store Headers, Pagination, Encryption & Restart Recovery
// ============================================================================

#[tokio::test]
async fn security_permissions_oauth_scopes_revocation_encryption_and_recovery() {
    let dir = TempDirGuard::new("nami-pw-persist");
    let store_path = dir.0.join("encrypted-pw-store.json");
    let enc_key_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let cipher = FieldCipher::from_encoded_key(enc_key_hex).unwrap();
    let file_store =
        Arc::new(FileBackedPersistenceStore::open(&store_path, Some(cipher.clone())).unwrap());

    let cfg = Config {
        personal_wealth_enabled: true,
        portfolio_encryption_key: Some(enc_key_hex.to_string()),
        ..Config::default()
    };
    let h = PwHarness::with_store(cfg.clone(), file_store);

    // Admin access reports enabled=true, visitor reports false
    let (st_v, _, acc_v) = h.api(Method::GET, "/api/access", None, None).await;
    assert_eq!(st_v, StatusCode::OK);
    assert_eq!(acc_v["personal_wealth_enabled"], false);

    let cookie = h.unlock_admin_cookie().await;
    let (st_a, _, acc_a) = h.api(Method::GET, "/api/access", Some(&cookie), None).await;
    assert_eq!(st_a, StatusCode::OK);
    assert_eq!(acc_a["personal_wealth_enabled"], true);

    // Expired admin session cookie -> 403
    let expired_tok =
        create_admin_token_with_exp(Some(&h.passcode), Utc::now().timestamp() - 120).unwrap();
    let expired_cookie = format!("nami_admin={expired_tok}");
    let (st_exp, _, _) = h
        .api(
            Method::GET,
            "/api/personal-wealth/overview",
            Some(&expired_cookie),
            None,
        )
        .await;
    assert_eq!(st_exp, StatusCode::FORBIDDEN);

    // Cross-site CSRF check on state-changing endpoint -> 403
    let csrf_req = Request::builder()
        .method(Method::POST)
        .uri("/api/personal-wealth/accounts")
        .header(HOST, "nami.example")
        .header(ORIGIN, "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .header(COOKIE, &cookie)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"name": "Bad", "account_kind": "bank_cash", "currency": "JPY"}).to_string(),
        ))
        .unwrap();
    let (st_csrf, _, _, _) = h.send(csrf_req).await;
    assert_eq!(st_csrf, StatusCode::FORBIDDEN);

    // Cache-Control: no-store & Vary on private responses + wrong household_id -> 403
    let (st_ov, headers_ov, _) = h
        .api(
            Method::GET,
            "/api/personal-wealth/overview",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_ov, StatusCode::OK);
    assert_eq!(
        headers_ov.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers_ov.get(VARY).and_then(|v| v.to_str().ok()),
        Some("Cookie, Authorization")
    );

    let (st_wrong_hh, _, _) = h
        .api(
            Method::GET,
            "/api/personal-wealth/overview?household_id=foreign_household",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_wrong_hh, StatusCode::FORBIDDEN);

    // Save a secret-named synthetic account to verify disk encryption + restart persistence + no legacy leak
    let secret_label = "SYNTH_PRIVATE_VAULT_ACCT_8899";
    let (st_cr, _, created_acct) = h
        .api(
            Method::POST,
            "/api/personal-wealth/accounts",
            Some(&cookie),
            Some(json!({
                "name": secret_label,
                "account_kind": "bank_cash",
                "currency": "JPY",
                "reported_value": 500000.0
            })),
        )
        .await;
    assert_eq!(
        st_cr,
        StatusCode::OK,
        "create account failed: {created_acct}"
    );
    let acct_id = created_acct["account_id"].as_str().unwrap().to_string();

    // Verify ciphertext on disk (no plaintext account label in file)
    let raw_disk = std::fs::read_to_string(&store_path).unwrap();
    assert!(
        !raw_disk.contains(secret_label),
        "Encrypted local store must never persist plaintext account labels"
    );

    // Legacy /api/export must NOT leak Personal Wealth records
    let (st_leg, _, leg_val) = h.api(Method::GET, "/api/export", Some(&cookie), None).await;
    assert_eq!(st_leg, StatusCode::OK);
    assert!(!leg_val.to_string().contains(secret_label));

    // MCP `search` must NOT leak Personal Wealth records
    let (st_srch, srch_val) = h
        .mcp_tool(&h.mcp_key, "search", json!({ "query": secret_label }))
        .await;
    assert_eq!(st_srch, StatusCode::OK);
    assert!(!srch_val.to_string().contains(secret_label));

    // Verify MCP tools/list pagination through ALL pages recovers exact 54 tools (34 + 20)
    let mut paged_names: Vec<String> = Vec::new();
    let mut cursor: Option<String> = Some("0".to_string());
    let mut page_count = 0usize;
    while let Some(cur) = cursor {
        page_count += 1;
        let (st_p, val_p) = h
            .mcp(
                Some(&h.mcp_key),
                "tools/list",
                json!({ "cursor": cur, "pageSize": 20 }),
            )
            .await;
        assert_eq!(st_p, StatusCode::OK);
        for t in val_p["result"]["tools"].as_array().unwrap() {
            paged_names.push(t["name"].as_str().unwrap().to_string());
            assert_eq!(t["inputSchema"]["type"].as_str(), Some("object"));
        }
        cursor = val_p["result"]["nextCursor"]
            .as_str()
            .map(ToString::to_string);
    }
    assert_eq!(page_count, 3, "54 tools at pageSize=20 must span 3 pages");
    assert_eq!(paged_names.len(), 54);
    let name_set: HashSet<&str> = paged_names.iter().map(String::as_str).collect();
    assert_eq!(
        name_set.len(),
        54,
        "All 54 MCP tools must have unique names"
    );
    for expected in PERSONAL_WEALTH_TOOL_NAMES {
        assert!(name_set.contains(expected), "Missing MCP tool '{expected}'");
    }

    // Verify resources/list exposes 4 personal wealth resources + prompt/list exposes household_wealth_review
    let (_, res_list) = h.mcp(Some(&h.mcp_key), "resources/list", json!({})).await;
    let uris: HashSet<&str> = res_list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    for u in [
        "nami://wealth/overview",
        "nami://wealth/balance-sheet",
        "nami://wealth/goals",
        "nami://wealth/plans",
    ] {
        assert!(uris.contains(u), "Missing MCP resource {u}");
    }
    let (_, pr_list) = h.mcp(Some(&h.mcp_key), "prompts/list", json!({})).await;
    assert!(pr_list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "household_wealth_review"));

    // Real OAuth 2.1 Granular Scope Enforcement + Dual-Check + Revocation
    let (tok_read, client_read) = h.mint_oauth_token("portfolio:read").await;
    let (tok_analytics_only, _) = h.mint_oauth_token("analytics:run").await;
    let (tok_write, _) = h.mint_oauth_token("portfolio:write").await;

    // portfolio:read can read balance sheet, overview resource, and read-only reconcile inspect
    let (_, nw_ok) = h.mcp_tool(&tok_read, "get_net_worth", json!({})).await;
    assert_eq!(
        nw_ok["result"]["isError"], false,
        "get_net_worth failed: {nw_ok}"
    );
    let (_, rr_ok) = h
        .mcp(
            Some(&tok_read),
            "resources/read",
            json!({ "uri": "nami://wealth/overview" }),
        )
        .await;
    assert!(rr_ok["result"]["contents"].is_array());
    let (_, rec_ok) = h
        .mcp_tool(
            &tok_read,
            "reconcile_wealth",
            json!({ "action": "inspect" }),
        )
        .await;
    assert_eq!(
        rec_ok["result"]["isError"], false,
        "reconcile inspect failed: {rec_ok}"
    );

    // Persisting an import preview requires portfolio:write (never allowed for portfolio:read alone)
    let (_, prev_read_denied) = h
        .mcp_tool(
            &tok_read,
            "import_wealth_snapshot",
            json!({
                "action": "preview",
                "source_kind": "csv",
                "data_shape": "dated_account_balances",
                "raw_text": "date,name,kind,currency,amount\n2026-06-01,Test Cash,bank_cash,JPY,10000"
            }),
        )
        .await;
    assert_eq!(prev_read_denied["result"]["isError"], true);
    let (_, prev_write_ok) = h
        .mcp_tool(
            &tok_write,
            "import_wealth_snapshot",
            json!({
                "action": "preview",
                "source_kind": "csv",
                "data_shape": "dated_account_balances",
                "raw_text": "date,name,kind,currency,amount\n2026-06-01,Test Cash,bank_cash,JPY,10000"
            }),
        )
        .await;
    assert_eq!(
        prev_write_ok["result"]["isError"], false,
        "preview with write failed: {prev_write_ok}"
    );

    // portfolio:read CANNOT write, apply, create goal, delete, run projection/MC/stress, optimize, or export
    for (tool, args) in [
        (
            "manage_wealth_accounts",
            json!({"action": "upsert", "account": {"name": "X", "account_kind": "bank_cash", "currency": "JPY"}}),
        ),
        (
            "manage_wealth_accounts",
            json!({"action": "delete", "account_id": acct_id, "confirm": true}),
        ),
        (
            "create_financial_goal",
            json!({"name": "G", "target_amount": 1000, "currency": "JPY"}),
        ),
        (
            "import_wealth_snapshot",
            json!({"action": "apply", "preview_id": "p1", "confirm_apply": true}),
        ),
        ("project_wealth", json!({"horizon_months": 12})),
        (
            "simulate_wealth_paths",
            json!({"horizon_months": 12, "num_paths": 100}),
        ),
        (
            "stress_household",
            json!({"name": "S", "equity_price_shock_pct": -0.1}),
        ),
        ("optimize_goal_allocation", json!({})),
        ("export_wealth_report", json!({"format": "json"})),
    ] {
        let (_, resp) = h.mcp_tool(&tok_read, tool, args).await;
        assert_eq!(
            resp["result"]["isError"], true,
            "portfolio:read token MUST NOT execute {tool}"
        );
    }

    // analytics:run WITHOUT portfolio:read CANNOT read/run on household data (dual-check!)
    for (tool, args) in [
        ("project_wealth", json!({"horizon_months": 12})),
        (
            "simulate_wealth_paths",
            json!({"horizon_months": 12, "num_paths": 100}),
        ),
        (
            "stress_household",
            json!({"name": "S", "equity_price_shock_pct": -0.1}),
        ),
    ] {
        let (_, resp) = h.mcp_tool(&tok_analytics_only, tool, args).await;
        assert_eq!(
            resp["result"]["isError"], true,
            "analytics:run without portfolio:read MUST be rejected on {tool}"
        );
    }
    let (_, rr_denied) = h
        .mcp(
            Some(&tok_analytics_only),
            "resources/read",
            json!({ "uri": "nami://wealth/balance-sheet" }),
        )
        .await;
    assert!(rr_denied["error"].is_object());

    // portfolio:write CANNOT delete (needs portfolio:admin) or export (needs reports:read)
    let (_, del_denied) = h
        .mcp_tool(
            &tok_write,
            "manage_wealth_accounts",
            json!({"action": "delete", "account_id": acct_id, "confirm": true}),
        )
        .await;
    assert_eq!(del_denied["result"]["isError"], true);
    let (_, exp_denied) = h
        .mcp_tool(
            &tok_write,
            "export_wealth_report",
            json!({"format": "json"}),
        )
        .await;
    assert_eq!(exp_denied["result"]["isError"], true);

    // Wrong household via MCP -> rejected
    let (_, wrong_hh_mcp) = h
        .mcp_tool(
            &tok_read,
            "get_net_worth",
            json!({ "household_id": "foreign_hh_99" }),
        )
        .await;
    assert_eq!(wrong_hh_mcp["result"]["isError"], true);

    // Unauthorized job status access -> not found
    let (st_job, _, _) = h
        .api(
            Method::GET,
            "/api/personal-wealth/jobs/nonexistent_job",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_job, StatusCode::NOT_FOUND);

    // Revoke tok_read via POST /oauth/revoke -> immediately 401
    let (st_rev, _, _, _) = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/revoke")
                .header(HOST, "nami.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "token={tok_read}&client_id={client_read}"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(st_rev, StatusCode::OK);
    let (st_after_rev, _) = h.mcp_tool(&tok_read, "get_net_worth", json!({})).await;
    assert_eq!(st_after_rev, StatusCode::UNAUTHORIZED);

    // Failed migration / corrupt restore leaves live household completely intact
    let (st_bad_restore, _, _) = h
        .api(
            Method::POST,
            "/api/personal-wealth/restore",
            Some(&cookie),
            Some(json!({
                "documents": [{
                    "collection": "pw_accounts",
                    "doc_id": "bad_doc",
                    "owner_id": "admin",
                    "household_id": "default",
                    "schema_version": 999,
                    "revision": 1,
                    "created_at": Utc::now().to_rfc3339(),
                    "updated_at": Utc::now().to_rfc3339(),
                    "payload": {}
                }]
            })),
        )
        .await;
    assert_eq!(st_bad_restore, StatusCode::UNPROCESSABLE_ENTITY);

    // Restart persistence: drop first server harness, reopen from encrypted file, verify account survives
    drop(h);
    let reopened = Arc::new(FileBackedPersistenceStore::open(&store_path, Some(cipher)).unwrap());
    let h2 = PwHarness::with_store(cfg, reopened);
    let cookie2 = h2.unlock_admin_cookie().await;
    let (st_bs2, _, bs2) = h2
        .api(
            Method::GET,
            "/api/personal-wealth/balance-sheet",
            Some(&cookie2),
            None,
        )
        .await;
    assert_eq!(st_bs2, StatusCode::OK);
    approx_eq(bs2["net_worth"].as_f64().unwrap(), 500_000.0, 1e-6);
    assert!(bs2["inclusions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|inc| inc["name"] == secret_label));
}

// ============================================================================
// 3. Independent Synthetic Examples A, B, C, D, E, F (HTTP + MCP Parity)
// ============================================================================

#[tokio::test]
async fn synthetic_examples_a_b_c_d_e_f_http_and_mcp_parity() {
    let cfg = Config {
        personal_wealth_enabled: true,
        ..Config::default()
    };
    let h = PwHarness::new(cfg);
    let cookie = h.unlock_admin_cookie().await;
    let as_of = "2026-06-01";

    // Configure household manual FX rates: USDJPY = 150, SGDJPY = 110 (=> USDSGD = 150/110)
    let (st_hh, _, hh_val) = h
        .api(
            Method::PUT,
            "/api/personal-wealth/household",
            Some(&cookie),
            Some(json!({
                "name": "Synthetic Verification Household",
                "base_reporting_currency": "JPY",
                "manual_fx_per_usd": {
                    "USD": 1.0,
                    "JPY": 150.0,
                    "SGD": 150.0 / 110.0
                }
            })),
        )
        .await;
    assert_eq!(st_hh, StatusCode::OK, "household update failed: {hh_val}");

    // ------------------------------------------------------------------------
    // Example A: Reconciliation and liquidity
    // ------------------------------------------------------------------------
    let seed_accounts = vec![
        json!({
            "account_id": "a_jpy_cash",
            "name": "JPY Checking",
            "account_kind": "bank_cash",
            "currency": "JPY",
            "reported_value": 1200000.0,
            "valuation_as_of": as_of,
            "liquidity_tier": "immediate_cash",
            "source_lineage": { "source_system": "personal_aggregator", "external_account_id": "ext_jpy_1" }
        }),
        json!({
            "account_id": "a_sgd_cash",
            "name": "SGD Multi-Currency Cash",
            "account_kind": "bank_cash",
            "currency": "SGD",
            "reported_value": 2000.0,
            "valuation_as_of": as_of,
            "liquidity_tier": "immediate_cash",
            "source_lineage": { "source_system": "overseas_brokerage_statement", "external_account_id": "ext_sgd_1" }
        }),
        json!({
            "account_id": "a_usd_eq",
            "name": "Synthetic Equity Lot 1",
            "account_kind": "equity",
            "currency": "USD",
            "ticker": "SYNTH_EQ",
            "units": 100.0,
            "quote_basis": "per_unit",
            "unit_price": 50.0,
            "valuation_as_of": as_of,
            "liquidity_tier": "marketable",
            "risk_modeled": true,
            "source_lineage": { "source_system": "overseas_brokerage_statement", "external_account_id": "ext_eq_1", "lot_key": "lot_1" }
        }),
        json!({
            "account_id": "a_pension",
            "name": "Restricted Pension",
            "account_kind": "pension",
            "currency": "JPY",
            "quote_basis": "value_only",
            "reported_value": 300000.0,
            "valuation_as_of": as_of,
            "liquidity_tier": "restricted",
            "risk_modeled": false,
            "source_lineage": { "source_system": "personal_aggregator", "external_account_id": "ext_pen_1" }
        }),
        json!({
            "account_id": "a_card",
            "name": "Primary Credit Card",
            "account_kind": "credit_card",
            "currency": "JPY",
            "is_liability": true,
            "reported_value": -120000.0,
            "valuation_as_of": as_of,
            "liquidity_tier": "immediate_cash",
            "source_lineage": { "source_system": "personal_aggregator", "external_account_id": "ext_card_1" }
        }),
    ];
    for acct in &seed_accounts {
        let (st, _, v) = h
            .api(
                Method::POST,
                "/api/personal-wealth/accounts",
                Some(&cookie),
                Some(acct.clone()),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "seed acct failed: {v}");
    }

    // Protect JPY 200,000 reserve
    let (st_res, _, v_res) = h
        .api(
            Method::POST,
            "/api/personal-wealth/reserves",
            Some(&cookie),
            Some(json!({
                "reserve_id": "res_jpy_200k",
                "name": "Protected JPY Reserve",
                "currency": "JPY",
                "target_amount": 200000.0
            })),
        )
        .await;
    assert_eq!(st_res, StatusCode::OK, "reserve failed: {v_res}");

    // Check Example A via HTTP
    let (st_a, _, bs_a_http) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/balance-sheet?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_a, StatusCode::OK);
    approx_eq(
        bs_a_http["gross_assets"].as_f64().unwrap(),
        2_470_000.0,
        1e-6,
    );
    approx_eq(bs_a_http["liabilities"].as_f64().unwrap(), 120_000.0, 1e-6);
    approx_eq(bs_a_http["net_worth"].as_f64().unwrap(), 2_350_000.0, 1e-6);
    approx_eq(
        bs_a_http["available_cash_after_commitments_base_ccy_only"]
            .as_f64()
            .unwrap(),
        880_000.0,
        1e-6,
    );
    approx_eq(
        bs_a_http["available_cash_after_commitments_all_ccy_spot"]
            .as_f64()
            .unwrap(),
        1_100_000.0,
        1e-6,
    );

    // Exact parity via MCP `get_balance_sheet`
    let (_, bs_a_mcp_resp) = h
        .mcp_tool(
            &h.mcp_key,
            "get_balance_sheet",
            json!({ "as_of_date": as_of, "reporting_currency": "JPY" }),
        )
        .await;
    assert_eq!(bs_a_mcp_resp["result"]["isError"], false);
    let bs_a_mcp = &bs_a_mcp_resp["result"]["structuredContent"];
    assert_eq!(bs_a_http["gross_assets"], bs_a_mcp["gross_assets"]);
    assert_eq!(bs_a_http["liabilities"], bs_a_mcp["liabilities"]);
    assert_eq!(bs_a_http["net_worth"], bs_a_mcp["net_worth"]);
    assert_eq!(
        bs_a_http["available_cash_after_commitments_base_ccy_only"],
        bs_a_mcp["available_cash_after_commitments_base_ccy_only"]
    );
    assert_eq!(
        bs_a_http["available_cash_after_commitments_all_ccy_spot"],
        bs_a_mcp["available_cash_after_commitments_all_ccy_spot"]
    );

    // ------------------------------------------------------------------------
    // Example C: Compounded Equity (-20%) + USD/JPY (-10%) Stress
    // ------------------------------------------------------------------------
    let stress_payload = json!({
        "name": "Example C Equity -20% + USDJPY -10%",
        "as_of_date": as_of,
        "reporting_currency": "JPY",
        "equity_price_shock_pct": -0.20,
        "fx_pair_shocks_pct": { "USDJPY": -0.10 }
    });
    let (st_c, _, stress_c_http) = h
        .api(
            Method::POST,
            "/api/personal-wealth/stress",
            Some(&cookie),
            Some(stress_payload.clone()),
        )
        .await;
    assert_eq!(st_c, StatusCode::OK, "stress C failed: {stress_c_http}");
    let res_c = &stress_c_http["result"];
    approx_eq(
        res_c["baseline_net_worth"].as_f64().unwrap(),
        2_350_000.0,
        1e-6,
    );
    approx_eq(
        res_c["stressed_net_worth"].as_f64().unwrap(),
        2_140_000.0,
        1e-6,
    );
    approx_eq(
        res_c["net_worth_change"].as_f64().unwrap(),
        -210_000.0,
        1e-6,
    );
    approx_eq(
        res_c["reconciliation"]["position_price_effect"]
            .as_f64()
            .unwrap(),
        -150_000.0,
        1e-6,
    );
    approx_eq(
        res_c["reconciliation"]["fx_effect"].as_f64().unwrap(),
        -75_000.0,
        1e-6,
    );
    approx_eq(
        res_c["reconciliation"]["compounded_interaction_effect"]
            .as_f64()
            .unwrap(),
        15_000.0,
        1e-6,
    );
    let eq_row = res_c["position_impacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["item_id"] == "a_usd_eq")
        .unwrap();
    approx_eq(
        eq_row["baseline_reporting"].as_f64().unwrap(),
        750_000.0,
        1e-6,
    );
    approx_eq(
        eq_row["stressed_reporting"].as_f64().unwrap(),
        540_000.0,
        1e-6,
    );
    approx_eq(
        eq_row["total_change_reporting"].as_f64().unwrap(),
        -210_000.0,
        1e-6,
    );
    assert!(res_c["reconciliation"]["unmodeled_item_ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "a_pension"));

    // Exact MCP parity on Example C
    let (_, stress_c_mcp) = h
        .mcp_tool(&h.mcp_key, "stress_household", stress_payload)
        .await;
    assert_eq!(stress_c_mcp["result"]["isError"], false);
    assert_eq!(
        stress_c_mcp["result"]["structuredContent"]["result"]["stressed_net_worth"],
        res_c["stressed_net_worth"]
    );
    assert_eq!(
        stress_c_mcp["result"]["structuredContent"]["result"]["reconciliation"]
            ["compounded_interaction_effect"],
        res_c["reconciliation"]["compounded_interaction_effect"]
    );

    // ------------------------------------------------------------------------
    // Example D: Goal Funding (SGD 2,000 earmarked to SGD 5,000 6-month goal)
    // ------------------------------------------------------------------------
    let (st_g1, _, v_g1) = h
        .api(
            Method::POST,
            "/api/personal-wealth/goals",
            Some(&cookie),
            Some(json!({
                "goal_id": "g_sgd_primary",
                "name": "SGD Relocation Deposit",
                "goal_kind": "relocation",
                "target_amount": 5000.0,
                "currency": "SGD",
                "deadline_date": "2026-12-01",
                "priority": 1,
                "reserved_account_ids": ["a_sgd_cash"],
                "eligible_account_ids": ["a_sgd_cash"],
                "contribution_rule": {
                    "monthly_amount": 0.0,
                    "source_currency": "SGD",
                    "allow_fx_conversion": false,
                    "expected_annual_return": 0.0
                }
            })),
        )
        .await;
    assert_eq!(st_g1, StatusCode::OK, "goal 1 failed: {v_g1}");

    let (st_g2, _, v_g2) = h
        .api(
            Method::POST,
            "/api/personal-wealth/goals",
            Some(&cookie),
            Some(json!({
                "goal_id": "g_sgd_secondary",
                "name": "Second SGD Buffer",
                "goal_kind": "custom",
                "target_amount": 2000.0,
                "currency": "SGD",
                "deadline_date": "2026-12-01",
                "priority": 2,
                "eligible_account_ids": ["a_sgd_cash"],
                "contribution_rule": {
                    "monthly_amount": 0.0,
                    "source_currency": "SGD",
                    "allow_fx_conversion": false,
                    "expected_annual_return": 0.0
                }
            })),
        )
        .await;
    assert_eq!(st_g2, StatusCode::OK, "goal 2 failed: {v_g2}");

    let (st_gd, _, goals_d_http) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/goals/evaluate?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_gd, StatusCode::OK);
    let g1 = goals_d_http["assessments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["goal_id"] == "g_sgd_primary")
        .unwrap();
    approx_eq(g1["allocated_today_native"].as_f64().unwrap(), 2000.0, 1e-6);
    approx_eq(g1["native_coverage_pct"].as_f64().unwrap(), 40.0, 1e-6);
    approx_eq(
        g1["uncovered_gap_today_native"].as_f64().unwrap(),
        3000.0,
        1e-6,
    );
    approx_eq(
        g1["required_monthly_contribution_native"].as_f64().unwrap(),
        500.0,
        1e-6,
    );
    approx_eq(
        g1["uncovered_gap_today_reporting"].as_f64().unwrap(),
        330_000.0,
        1e-6,
    );
    assert!(!g1["funding_constraints"].as_array().unwrap().is_empty());

    // Second SGD goal gets ZERO of the already-allocated SGD 2,000
    let g2 = goals_d_http["assessments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["goal_id"] == "g_sgd_secondary")
        .unwrap();
    approx_eq(g2["allocated_today_native"].as_f64().unwrap(), 0.0, 1e-6);

    // Exact MCP parity on Example D
    let (_, goals_d_mcp) = h
        .mcp_tool(
            &h.mcp_key,
            "manage_financial_goals",
            json!({ "action": "evaluate", "as_of_date": as_of, "reporting_currency": "JPY" }),
        )
        .await;
    assert_eq!(goals_d_mcp["result"]["isError"], false);
    assert_eq!(
        goals_d_mcp["result"]["structuredContent"]["assessments"],
        goals_d_http["assessments"]
    );

    // ------------------------------------------------------------------------
    // Example B: Overlap, Aggregate Control Total, Distinct Lot, Unpriced Item,
    //            Partial Import, Concurrent Single-Write Apply & Revert Audit Trail
    // ------------------------------------------------------------------------
    let (st_agg, _, v_agg) = h
        .api(
            Method::POST,
            "/api/personal-wealth/snapshots",
            Some(&cookie),
            Some(json!({
                "snapshot_id": "snap_agg_control",
                "as_of_date": as_of,
                "source_label": "Consolidated Control Total",
                "snapshot_scope": "consolidated_aggregate",
                "items": [{
                    "item_id": "agg_1",
                    "name": "Total Household Assets Control",
                    "account_kind": "bank_cash",
                    "currency": "JPY",
                    "reported_value": 2470000.0
                }]
            })),
        )
        .await;
    assert_eq!(st_agg, StatusCode::OK, "snapshot agg failed: {v_agg}");

    // Import preview of repeated JPY cash file
    let csv_repeat = "date,account_id,name,kind,currency,amount\n2026-06-01,ext_jpy_1,JPY Checking,bank_cash,JPY,1200000\n";
    let (st_prev, _, prev_val) = h
        .api(
            Method::POST,
            "/api/personal-wealth/imports/preview",
            Some(&cookie),
            Some(json!({
                "source_kind": "csv",
                "data_shape": "dated_account_balances",
                "source_label": "Repeat Bank Export",
                "balance_as_of_date": as_of,
                "raw_text": csv_repeat
            })),
        )
        .await;
    assert_eq!(st_prev, StatusCode::OK, "preview failed: {prev_val}");
    let preview_id = prev_val["preview_id"].as_str().unwrap().to_string();
    let digest = prev_val["normalized_input_digest"]
        .as_str()
        .unwrap()
        .to_string();

    // Concurrent replay of identical apply request -> exactly ONE write, others idempotent_replay=true
    let apply_body = json!({
        "preview_id": preview_id,
        "expected_input_digest": digest,
        "confirm_apply": true,
        "allow_removals": false,
        "idempotency_key": "idem_concurrent_b_1"
    });
    let apply_url = format!("/api/personal-wealth/imports/{preview_id}/apply");
    let (r1, r2, r3) = tokio::join!(
        h.api(
            Method::POST,
            &apply_url,
            Some(&cookie),
            Some(apply_body.clone())
        ),
        h.api(
            Method::POST,
            &apply_url,
            Some(&cookie),
            Some(apply_body.clone())
        ),
        h.api(
            Method::POST,
            &apply_url,
            Some(&cookie),
            Some(apply_body.clone())
        ),
    );
    assert_eq!(r1.0, StatusCode::OK, "r1 failed: {}", r1.2);
    assert_eq!(r2.0, StatusCode::OK, "r2 failed: {}", r2.2);
    assert_eq!(r3.0, StatusCode::OK, "r3 failed: {}", r3.2);
    let fresh_writes = [&r1.2, &r2.2, &r3.2]
        .iter()
        .filter(|v| v["idempotent_replay"] == false)
        .count();
    let replays = [&r1.2, &r2.2, &r3.2]
        .iter()
        .filter(|v| v["idempotent_replay"] == true)
        .count();
    assert_eq!(
        fresh_writes, 1,
        "Concurrent identical applies must execute exactly one write"
    );
    assert_eq!(
        replays, 2,
        "Duplicate concurrent calls must return idempotent replay"
    );

    // Verify totals from A are STILL completely unchanged (partial import preserved all other accounts)
    let (_, _, bs_after_overlap) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/balance-sheet?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    approx_eq(
        bs_after_overlap["gross_assets"].as_f64().unwrap(),
        2_470_000.0,
        1e-6,
    );
    approx_eq(
        bs_after_overlap["net_worth"].as_f64().unwrap(),
        2_350_000.0,
        1e-6,
    );

    // Stale preview rejection: create preview, bump household revision, then attempt apply -> 409 Conflict
    let (_, _, stale_prev) = h
        .api(
            Method::POST,
            "/api/personal-wealth/imports/preview",
            Some(&cookie),
            Some(json!({
                "source_kind": "csv",
                "data_shape": "dated_account_balances",
                "source_label": "Stale Check Export",
                "balance_as_of_date": as_of,
                "raw_text": csv_repeat
            })),
        )
        .await;
    let stale_pid = stale_prev["preview_id"].as_str().unwrap();
    let stale_dig = stale_prev["normalized_input_digest"].as_str().unwrap();
    let (st_bump, _, _) = h
        .api(
            Method::PUT,
            "/api/personal-wealth/household",
            Some(&cookie),
            Some(json!({ "name": "Synthetic Verification Household (Rev Bumped)" })),
        )
        .await;
    assert_eq!(st_bump, StatusCode::OK);
    let (st_stale_apply, _, _) = h
        .api(
            Method::POST,
            &format!("/api/personal-wealth/imports/{stale_pid}/apply"),
            Some(&cookie),
            Some(json!({
                "preview_id": stale_pid,
                "expected_input_digest": stale_dig,
                "confirm_apply": true
            })),
        )
        .await;
    assert_eq!(st_stale_apply, StatusCode::CONFLICT);

    // Import new distinct lot of same ticker + unpriced position -> apply -> verify -> revert!
    let csv_lot_and_unknown = concat!(
        "date,account_id,name,kind,currency,ticker,units,unit_price,lot_key,amount\n",
        "2026-06-01,ext_eq_lot2,Synthetic Equity Lot 2,equity,USD,SYNTH_EQ,20,50,lot_2,\n",
        "2026-06-01,ext_unpriced_1,Private Unpriced Holding,manual_asset,JPY,,,,,\n"
    );
    let (_, _, prev2) = h
        .api(
            Method::POST,
            "/api/personal-wealth/imports/preview",
            Some(&cookie),
            Some(json!({
                "source_kind": "csv",
                "data_shape": "latest_named_holdings",
                "source_label": "Brokerage Lot 2 + Unpriced",
                "balance_as_of_date": as_of,
                "raw_text": csv_lot_and_unknown
            })),
        )
        .await;
    let p2_id = prev2["preview_id"].as_str().unwrap();
    let p2_dig = prev2["normalized_input_digest"].as_str().unwrap();

    let (st_ap2, _, ap2) = h
        .api(
            Method::POST,
            &format!("/api/personal-wealth/imports/{p2_id}/apply"),
            Some(&cookie),
            Some(json!({
                "preview_id": p2_id,
                "expected_input_digest": p2_dig,
                "confirm_apply": true
            })),
        )
        .await;
    assert_eq!(st_ap2, StatusCode::OK, "apply2 failed: {ap2}");
    let audit2_id = ap2["audit_id"].as_str().unwrap().to_string();

    // Distinct lot increased gross assets by 20 * 50 * 150 = 150,000 -> 2,620,000; unknown_value_count == 1
    let (_, _, bs_b) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/balance-sheet?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    approx_eq(bs_b["gross_assets"].as_f64().unwrap(), 2_620_000.0, 1e-6);
    assert_eq!(bs_b["unknown_value_count"].as_u64().unwrap(), 1);
    assert!(bs_b["subtotal_label"]
        .as_str()
        .unwrap()
        .contains("Known subtotal"));

    // Revert import via audit_id -> cleanly restores A totals (2,470,000) and unknown_value_count == 0
    let (st_rev2, _, _) = h
        .api(
            Method::POST,
            &format!("/api/personal-wealth/imports/{audit2_id}/revert"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_rev2, StatusCode::OK);
    let (_, _, bs_reverted) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/balance-sheet?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    approx_eq(
        bs_reverted["gross_assets"].as_f64().unwrap(),
        2_470_000.0,
        1e-6,
    );
    assert_eq!(bs_reverted["unknown_value_count"].as_u64().unwrap(), 0);

    // ------------------------------------------------------------------------
    // Example E: Cash flow accounting (income, card purchase, card settlement,
    //            internal transfer, overlapping monthly summary, business/mortgage)
    // ------------------------------------------------------------------------
    let cf_entries = vec![
        json!({
            "entry_id": "cf_inc",
            "date": "2026-05-25",
            "amount": 400000.0,
            "currency": "JPY",
            "kind": "take_home_income",
            "category": "Salary",
            "entity_scope": "household"
        }),
        json!({
            "entry_id": "cf_card_buy",
            "date": "2026-05-10",
            "amount": 60000.0,
            "currency": "JPY",
            "kind": "card_purchase",
            "category": "Groceries",
            "essential": true,
            "entity_scope": "household"
        }),
        json!({
            "entry_id": "cf_card_settle",
            "date": "2026-05-27",
            "amount": 60000.0,
            "currency": "JPY",
            "kind": "card_settlement",
            "category": "Card Repayment",
            "entity_scope": "household"
        }),
        json!({
            "entry_id": "cf_xfer",
            "date": "2026-05-28",
            "amount": 100000.0,
            "currency": "JPY",
            "kind": "internal_transfer",
            "category": "Savings Move",
            "entity_scope": "household"
        }),
        // Overlapping monthly summary for the SAME month -> MUST NOT double count
        json!({
            "entry_id": "cf_overlap_sum",
            "date": "2026-05-31",
            "amount": 60000.0,
            "currency": "JPY",
            "kind": "expense",
            "category": "Groceries",
            "is_summary_row": true,
            "period_month": "2026-05",
            "entity_scope": "household"
        }),
        // Separate month with business revenue vs owner distribution, reimbursement, mortgage split
        json!({
            "entry_id": "cf_biz_rev",
            "date": "2026-04-15",
            "amount": 800000.0,
            "currency": "JPY",
            "kind": "gross_business_revenue",
            "category": "Consulting",
            "entity_scope": "business"
        }),
        json!({
            "entry_id": "cf_biz_dist",
            "date": "2026-04-28",
            "amount": 300000.0,
            "currency": "JPY",
            "kind": "owner_distribution",
            "category": "Owner Draw",
            "entity_scope": "household"
        }),
        json!({
            "entry_id": "cf_mort_int",
            "date": "2026-04-27",
            "amount": 35000.0,
            "currency": "JPY",
            "kind": "loan_interest",
            "category": "Mortgage Interest",
            "essential": true,
            "entity_scope": "household"
        }),
        json!({
            "entry_id": "cf_mort_prin",
            "date": "2026-04-27",
            "amount": 95000.0,
            "currency": "JPY",
            "kind": "loan_principal",
            "category": "Mortgage Principal",
            "entity_scope": "household"
        }),
        // Formula injection payload in category/description to prove CSV sanitizer
        json!({
            "entry_id": "cf_reimb",
            "date": "2026-04-20",
            "amount": 15000.0,
            "currency": "JPY",
            "kind": "reimbursement",
            "category": "=SUM(A1:A5)",
            "description": "+cmd|' /C calc'!A0",
            "entity_scope": "household"
        }),
    ];
    for cf in &cf_entries {
        let (st, _, v) = h
            .api(
                Method::POST,
                "/api/personal-wealth/cashflows",
                Some(&cookie),
                Some(cf.clone()),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "cashflow seed failed: {v}");
    }

    let (st_e, _, cf_e_http) = h
        .api(
            Method::GET,
            &format!("/api/personal-wealth/cashflows/analyze?as_of_date={as_of}&reporting_currency=JPY&entity_view=household_only"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_e, StatusCode::OK);
    let may = cf_e_http["months"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["month"] == "2026-05")
        .unwrap();
    approx_eq(may["income"].as_f64().unwrap(), 400_000.0, 1e-6);
    approx_eq(may["actual_spending"].as_f64().unwrap(), 60_000.0, 1e-6);
    approx_eq(may["economic_saving"].as_f64().unwrap(), 340_000.0, 1e-6);
    approx_eq(may["saving_rate"].as_f64().unwrap(), 0.85, 1e-6);
    approx_eq(may["closing_card_debt_delta"].as_f64().unwrap(), 0.0, 1e-6);
    assert_eq!(
        may["summary_rows_ignored_due_to_itemized"]
            .as_u64()
            .unwrap(),
        1
    );

    // April proves: business gross revenue (800k) excluded from household income (only 300k owner draw);
    // mortgage interest (35k) counted as spending while principal (95k) is financing!
    let apr = cf_e_http["months"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["month"] == "2026-04")
        .unwrap();
    approx_eq(apr["income"].as_f64().unwrap(), 300_000.0, 1e-6);
    approx_eq(
        apr["loan_interest_expense"].as_f64().unwrap(),
        35_000.0,
        1e-6,
    );
    approx_eq(apr["loan_principal_paid"].as_f64().unwrap(), 95_000.0, 1e-6);

    // Exact MCP parity on Example E
    let (_, cf_e_mcp) = h
        .mcp_tool(
            &h.mcp_key,
            "analyze_cashflow",
            json!({ "as_of_date": as_of, "reporting_currency": "JPY", "entity_view": "household_only" }),
        )
        .await;
    assert_eq!(cf_e_mcp["result"]["isError"], false);
    assert_eq!(
        cf_e_mcp["result"]["structuredContent"]["months"],
        cf_e_http["months"]
    );

    // ------------------------------------------------------------------------
    // Example F: Zero-Vol MC == Deterministic, Seed Replay, Combined Stress,
    //            CSV Formula-Injection Guard, and Allocation Certification Guardrail
    // ------------------------------------------------------------------------
    let zero_vol_assumptions = json!({
        "annual_inflation_rate": 0.02,
        "expected_equity_return": 0.05,
        "expected_equity_vol": 0.0,
        "expected_bond_return": 0.02,
        "expected_bond_vol": 0.0,
        "expected_cash_return": 0.0,
        "annual_fx_vol": 0.0,
        "equity_fx_correlation": 0.0,
        "annual_fee_rate": 0.0,
        "annual_tax_drag": 0.0,
        "default_horizon_months": 36
    });
    // Save active plan with explicit monthly income/expenses
    let (st_pl, _, pl_val) = h
        .api(
            Method::POST,
            "/api/personal-wealth/plans",
            Some(&cookie),
            Some(json!({
                "plan_id": "plan_f_zero_vol",
                "name": "Zero-Vol Baseline Plan",
                "is_active": true,
                "reporting_currency": "JPY",
                "assumptions": zero_vol_assumptions,
                "monthly_income_by_currency": { "JPY": 400000.0 },
                "monthly_essential_expense_by_currency": { "JPY": 200000.0 },
                "monthly_discretionary_expense_by_currency": { "JPY": 50000.0 },
                "monthly_business_distribution_by_currency": { "JPY": 150000.0 }
            })),
        )
        .await;
    assert_eq!(st_pl, StatusCode::OK, "plan save failed: {pl_val}");

    let (st_det, _, det_http) = h
        .api(
            Method::POST,
            "/api/personal-wealth/project",
            Some(&cookie),
            Some(json!({
                "plan_id": "plan_f_zero_vol",
                "as_of_date": as_of,
                "reporting_currency": "JPY",
                "horizon_months": 36,
                "save_run": true,
                "label": "Zero-Vol Baseline Projection"
            })),
        )
        .await;
    assert_eq!(st_det, StatusCode::OK, "project failed: {det_http}");
    let det_terminal = det_http["result"]["terminal_net_worth_nominal"]
        .as_f64()
        .unwrap();

    let mc_payload = json!({
        "plan_id": "plan_f_zero_vol",
        "as_of_date": as_of,
        "reporting_currency": "JPY",
        "horizon_months": 36,
        "num_paths": 200,
        "seed": 20261213,
        "save_run": true,
        "label": "Zero-Vol MC Verification"
    });
    let (st_mc1, _, mc1) = h
        .api(
            Method::POST,
            "/api/personal-wealth/simulate",
            Some(&cookie),
            Some(mc_payload.clone()),
        )
        .await;
    assert_eq!(st_mc1, StatusCode::OK, "mc1 failed: {mc1}");
    approx_eq(
        mc1["result"]["terminal_net_worth_p10_nominal"]
            .as_f64()
            .unwrap(),
        det_terminal,
        1.0,
    );
    approx_eq(
        mc1["result"]["terminal_net_worth_p50_nominal"]
            .as_f64()
            .unwrap(),
        det_terminal,
        1.0,
    );
    approx_eq(
        mc1["result"]["terminal_net_worth_p90_nominal"]
            .as_f64()
            .unwrap(),
        det_terminal,
        1.0,
    );

    // Seed replay via MCP produces identical P10/P50/P90
    let (_, mc_mcp) = h
        .mcp_tool(&h.mcp_key, "simulate_wealth_paths", mc_payload)
        .await;
    assert_eq!(
        mc_mcp["result"]["isError"], false,
        "mc mcp failed: {mc_mcp}"
    );
    assert_eq!(
        mc_mcp["result"]["structuredContent"]["result"]["terminal_net_worth_p50_nominal"],
        mc1["result"]["terminal_net_worth_p50_nominal"]
    );

    // Combined stress: housing support loss + lower business distributions + earlier FX payment
    let (st_f_stress, _, f_stress) = h
        .api(
            Method::POST,
            "/api/personal-wealth/stress",
            Some(&cookie),
            Some(json!({
                "name": "Housing Support Loss + Business Drop + Early FX Payment",
                "as_of_date": as_of,
                "reporting_currency": "JPY",
                "plan_id": "plan_f_zero_vol",
                "equity_price_shock_pct": -0.15,
                "fx_shocks_vs_reporting_pct": { "SGD": 0.15 },
                "housing_support_loss_monthly": 250000.0,
                "business_distribution_shock_pct": -0.80,
                "accelerated_payment": {
                    "label": "Earlier Overseas Deposit",
                    "amount": 10000.0,
                    "currency": "SGD",
                    "month_offset": 2,
                    "target_goal_id": "g_sgd_primary"
                },
                "horizon_months": 12
            })),
        )
        .await;
    assert_eq!(st_f_stress, StatusCode::OK, "stress F failed: {f_stress}");
    let f_res = &f_stress["result"];
    assert!(
        f_res["first_liquidity_breach_date"].is_string(),
        "Combined stress must report first liquidity breach date: {f_res}"
    );
    assert!(
        f_res["affected_goals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["uncovered_gap_today_native"].as_f64().unwrap_or(0.0) > 0.0),
        "Combined stress must identify underfunded goal(s)"
    );

    // Goal-aware allocation proposal fails closed without linked tradable portfolio
    let (st_opt, _, opt_val) = h
        .api(
            Method::POST,
            "/api/personal-wealth/optimize-allocation",
            Some(&cookie),
            Some(json!({
                "reporting_currency": "JPY",
                "preserve_wrappers": ["NISA", "Retirement"]
            })),
        )
        .await;
    assert_eq!(st_opt, StatusCode::OK, "opt failed: {opt_val}");
    assert_eq!(opt_val["result"]["certified"], false);
    assert_eq!(opt_val["result"]["acceptance_blocked"], true);
    assert!(!opt_val["result"]["blocking_reasons"]
        .as_array()
        .unwrap()
        .is_empty());

    // CSV export formula-injection protection
    let (st_csv, _, csv_val) = h
        .api(
            Method::GET,
            &format!("/api/personal-wealth/export?format=csv&as_of_date={as_of}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_csv, StatusCode::OK);
    let csv_text = csv_val.as_str().unwrap_or("");
    assert!(!csv_text.contains("\n=SUM("));
    assert!(!csv_text.contains(",=SUM("));

    // Overview endpoint answers all 3 headline questions
    let (st_ov, _, ov_val) = h
        .api(
            Method::GET,
            &format!("/api/personal-wealth/overview?as_of_date={as_of}&reporting_currency=JPY"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_ov, StatusCode::OK);
    assert!(ov_val["balance_sheet"]["net_worth"].is_f64());
    assert!(ov_val["runway"].is_object());
    assert!(ov_val["goals_summary"].is_object());
    assert!(ov_val["insights"].is_object());
}

// ============================================================================
// 4. 30-Year (360-Month) x 10,000-Path Seeded Monte Carlo Benchmark
// ============================================================================

#[test]
fn benchmark_30y_10000_paths_within_deployment_limits() {
    let as_of = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
    let now = Utc::now();
    let mut fx_map = IndexMap::new();
    fx_map.insert("USD".to_string(), 1.0);
    fx_map.insert("JPY".to_string(), 150.0);
    fx_map.insert("SGD".to_string(), 1.36);

    let hh = HouseholdConfigRecord {
        household_id: "bench_hh".into(),
        owner_id: "admin".into(),
        name: "Benchmark Household".into(),
        base_reporting_currency: "JPY".into(),
        members: vec![],
        linked_portfolio_ids: vec![],
        linked_group_ids: vec![],
        linked_tag_filters: vec![],
        manual_fx_per_usd: fx_map.clone(),
        fx_as_of_date: Some(as_of),
        default_assumptions: Default::default(),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        archived: false,
        created_at: now,
        updated_at: now,
    };
    let accounts = vec![
        WealthAccountRecord {
            account_id: "b_cash".into(),
            owner_id: "admin".into(),
            household_id: "bench_hh".into(),
            name: "Cash".into(),
            institution_label: None,
            account_kind: WealthAccountKind::BankCash,
            entity_scope: EntityScope::Household,
            member_label: Some("self".into()),
            currency: "JPY".into(),
            is_liability: false,
            is_future_commitment: false,
            units: None,
            quote_basis: QuoteBasis::FaceValue,
            unit_price: None,
            reported_value: Some(5_000_000.0),
            ticker: None,
            valuation_source: "manual".into(),
            valuation_as_of: Some(as_of),
            liquidity_tier: WealthLiquidityTier::ImmediateCash,
            available_from_date: None,
            maturity_date: None,
            restrictions: vec![],
            tax_wrapper: None,
            locked: false,
            risk_modeled: false,
            mortgage_terms: None,
            source_lineage: Default::default(),
            tags: vec![],
            notes: None,
            archived: false,
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            revision: 1,
            created_at: now,
            updated_at: now,
        },
        WealthAccountRecord {
            account_id: "b_eq".into(),
            owner_id: "admin".into(),
            household_id: "bench_hh".into(),
            name: "Global Equity".into(),
            institution_label: None,
            account_kind: WealthAccountKind::Equity,
            entity_scope: EntityScope::Household,
            member_label: Some("self".into()),
            currency: "USD".into(),
            is_liability: false,
            is_future_commitment: false,
            units: Some(1000.0),
            quote_basis: QuoteBasis::PerUnit,
            unit_price: Some(120.0),
            reported_value: None,
            ticker: Some("SYNTH_EQ".into()),
            valuation_source: "manual".into(),
            valuation_as_of: Some(as_of),
            liquidity_tier: WealthLiquidityTier::Marketable,
            available_from_date: None,
            maturity_date: None,
            restrictions: vec![],
            tax_wrapper: None,
            locked: false,
            risk_modeled: true,
            mortgage_terms: None,
            source_lineage: Default::default(),
            tags: vec![],
            notes: None,
            archived: false,
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            revision: 1,
            created_at: now,
            updated_at: now,
        },
    ];
    let bs = compute_household_balance_sheet(&BalanceSheetInput {
        household: &hh,
        accounts: &accounts,
        snapshots: &[],
        linked_positions: &[],
        reserves: &[],
        goals: &[],
        fx_per_usd: &fx_map,
        as_of_date: as_of,
        reporting_currency: "JPY",
        entity_view: EntityViewMode::HouseholdOnly,
        stale_days_threshold: 30,
    });
    let mut plan = WealthPlanRecord {
        plan_id: "bench_plan".into(),
        owner_id: "admin".into(),
        household_id: "bench_hh".into(),
        name: "30Y Benchmark Plan".into(),
        version: 1,
        is_active: true,
        reporting_currency: "JPY".into(),
        assumptions: Default::default(),
        events: vec![],
        goal_priority_overrides: IndexMap::new(),
        goal_contribution_overrides: IndexMap::new(),
        monthly_income_by_currency: IndexMap::new(),
        monthly_essential_expense_by_currency: IndexMap::new(),
        monthly_discretionary_expense_by_currency: IndexMap::new(),
        monthly_business_distribution_by_currency: IndexMap::new(),
        notes: None,
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    plan.monthly_income_by_currency
        .insert("JPY".into(), 500_000.0);
    plan.monthly_essential_expense_by_currency
        .insert("JPY".into(), 250_000.0);
    plan.monthly_discretionary_expense_by_currency
        .insert("JPY".into(), 100_000.0);

    let cfg = MonteCarloConfig {
        horizon_months: 360,
        num_paths: 10_000,
        seed: 20261213,
        batch_size: 1_000,
        ..Default::default()
    };
    let t0 = Instant::now();
    let res = run_long_horizon_monte_carlo(&bs, &[], &plan, None, &cfg, &fx_map, as_of, None)
        .expect("30Y x 10k MC must succeed");
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "BENCHMARK_30Y_10K: elapsed_ms={elapsed_ms:.1} peak_batch_bytes={} p10={:.0} p50={:.0} p90={:.0} joint_success={:.3}",
        res.peak_batch_memory_bytes,
        res.terminal_net_worth_p10_nominal,
        res.terminal_net_worth_p50_nominal,
        res.terminal_net_worth_p90_nominal,
        res.joint_goal_success_probability,
    );
    assert_eq!(res.horizon_months, 360);
    assert_eq!(res.num_paths, 10_000);
    assert!(
        res.peak_batch_memory_bytes < 64 * 1024 * 1024,
        "Peak batch memory must stay well under 64 MiB"
    );
    assert!(res.terminal_net_worth_p90_nominal > res.terminal_net_worth_p50_nominal);
    assert!(res.terminal_net_worth_p50_nominal > res.terminal_net_worth_p10_nominal);

    let _ = PersonalWealthStoredDoc {
        doc_id: "d".into(),
        collection: PersonalWealthCollection::Accounts,
        owner_id: "admin".into(),
        household_id: "bench_hh".into(),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
        payload: json!({}),
    };
}

#[tokio::test]
async fn phase72_integration_four_flag_mcp_matrix_jp_fund_bridge_and_strict_goal_optimizer_block() {
    // 1. Verify all 4 MCP feature-flag combinations expose exact tool counts at version 0.3.0.
    for (pred, pw, expected_count) in [
        (false, false, 34usize),
        (true, false, 39usize),
        (false, true, 54usize),
        (true, true, 59usize),
    ] {
        let cfg = Config {
            predictive_stress_enabled: pred,
            personal_wealth_enabled: pw,
            ..Config::default()
        };
        let h = PwHarness::new(cfg);
        let (st_init, init_val) = h
            .mcp(
                Some(&h.mcp_key),
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "phase72-matrix", "version": "1.0" }
                }),
            )
            .await;
        assert_eq!(st_init, StatusCode::OK);
        assert_eq!(init_val["result"]["serverInfo"]["version"], "0.3.0");

        let (st_list, list_val) = h.mcp(Some(&h.mcp_key), "tools/list", json!({})).await;
        assert_eq!(st_list, StatusCode::OK);
        let tools = list_val["result"]["tools"].as_array().unwrap();
        assert_eq!(
            tools.len(),
            expected_count,
            "Unexpected MCP tool count for predictive={pred}, personal_wealth={pw}"
        );
    }

    // 2. Verify linking a multi-asset saved portfolio (JP 10,000-unit fund at unit_multiplier=0.0001
    //    + concentrated equity + diversified ETF + JPY cash) into Personal Wealth:
    //    - detects QuoteBasis::Per10000Units accurately
    //    - reconciles MTM balance sheet without double-counting
    //    - blocks `optimize_goal_allocation` via Phase 72's strict validator when `max_turnover`
    //      cannot satisfy concentration/rounding bounds, surfacing `upstream_feasibility_status`,
    //      `upstream_trade_ready = false`, `upstream_min_required_turnover`, and `upstream_run_manifest`.
    let cfg = Config {
        predictive_stress_enabled: true,
        personal_wealth_enabled: true,
        ..Config::default()
    };
    let h = PwHarness::new(cfg);
    let cookie = h.unlock_admin_cookie().await;
    let as_of = "2026-12-11";

    // Create synthetic multi-asset saved portfolio with concentrated NVDA (>53% > default 35% cap),
    // SPY core ETF, and JP mutual fund quoted per 10,000 units (`unit_multiplier = 0.0001`).
    let (st_pf, _, pf_val) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Synthetic JP Multi-Asset",
                "holdings_mode": "shares",
                "reporting_currency": "JPY",
                "account": "JP-Broker-Main",
                "owner_label": "Personal",
                "positions": [
                    {
                        "position_id": "pos_nvda",
                        "instrument_name": "NVIDIA Corp",
                        "ticker": "NVDA",
                        "asset_class": "us_equity",
                        "input_mode": "shares",
                        "quantity": 800.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "JP-Broker-Main",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "pos_spy",
                        "instrument_name": "S&P 500 ETF",
                        "ticker": "SPY",
                        "asset_class": "etf",
                        "input_mode": "shares",
                        "quantity": 100.0,
                        "unit_multiplier": 1.0,
                        "currency": "USD",
                        "account": "JP-Broker-Main",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "valuation_method": "direct_market"
                    },
                    {
                        "position_id": "pos_jpfund",
                        "instrument_name": "Rakuten Plus All Country",
                        "ticker": "RAKUTEN-AC",
                        "asset_class": "jp_mutual_fund",
                        "input_mode": "fund_units",
                        "quantity": 1000000.0,
                        "unit_multiplier": 0.0001,
                        "currency": "JPY",
                        "manual_price": 24500.0,
                        "account": "JP-Broker-Main",
                        "owner_label": "Personal",
                        "tax_wrapper": "NISA",
                        "valuation_method": "manual_price"
                    },
                    {
                        "position_id": "pos_cash",
                        "instrument_name": "JPY Cash",
                        "ticker": "CASH:JPY",
                        "asset_class": "cash",
                        "input_mode": "monetary_balance",
                        "quantity": 500000.0,
                        "unit_multiplier": 1.0,
                        "currency": "JPY",
                        "account": "JP-Broker-Main",
                        "owner_label": "Personal",
                        "tax_wrapper": "Taxable",
                        "valuation_method": "cash_par"
                    }
                ]
            })),
        )
        .await;
    assert_eq!(st_pf, StatusCode::OK, "create portfolio failed: {pf_val}");
    let pf_id = pf_val["id"].as_str().unwrap().to_string();

    // Link portfolio to Personal Wealth household
    let (st_hh, _, hh_val) = h
        .api(
            Method::PUT,
            "/api/personal-wealth/household",
            Some(&cookie),
            Some(json!({
                "base_reporting_currency": "JPY",
                "linked_portfolio_ids": [pf_id.clone()],
                "manual_fx_per_usd": { "JPY": 150.0 }
            })),
        )
        .await;
    assert_eq!(st_hh, StatusCode::OK, "link household failed: {hh_val}");

    // Verify linked balance sheet recognizes JP fund `per_10000_units` quote basis cleanly
    let (st_bs, _, bs_val) = h
        .api(
            Method::GET,
            &format!(
                "/api/personal-wealth/balance-sheet?as_of_date={as_of}&reporting_currency=JPY"
            ),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(
        st_bs,
        StatusCode::OK,
        "linked balance sheet failed: {bs_val}"
    );
    let inclusions = bs_val["inclusions"].as_array().unwrap();
    let jp_fund_row = inclusions
        .iter()
        .find(|r| {
            r["name"]
                .as_str()
                .is_some_and(|n| n.contains("Rakuten Plus All Country"))
        })
        .expect("Rakuten Plus All Country must appear in linked balance sheet inclusions");
    assert_eq!(
        jp_fund_row["quote_basis"], "per10000_units",
        "JP fund with unit_multiplier=0.0001 must map to QuoteBasis::Per10000Units"
    );

    // Run goal-aware allocation with an impossible tight 1% turnover cap against concentrated NVDA
    // (>53% weight vs default 35% single-name cap -> proven infeasible under Phase 72 validator!)
    let (st_opt, _, opt_val) = h
        .api(
            Method::POST,
            "/api/personal-wealth/optimize-allocation",
            Some(&cookie),
            Some(json!({
                "reporting_currency": "JPY",
                "selector": {
                    "portfolio_id": pf_id,
                    "reporting_currency": "JPY",
                    "as_of_date": as_of,
                    "include_proxies": true
                },
                "max_turnover": 0.01,
                "preserve_wrappers": ["NISA"],
                "save_run": false
            })),
        )
        .await;
    assert_eq!(st_opt, StatusCode::OK, "goal allocation failed: {opt_val}");
    let res = &opt_val["result"];
    assert_eq!(
        res["upstream_optimizer_used"], true,
        "Expected upstream_optimizer_used=true, got opt_val={opt_val}"
    );
    assert_eq!(res["certified"], false);
    assert_eq!(res["acceptance_blocked"], true);
    assert_eq!(res["upstream_trade_ready"], false);
    assert!(
        matches!(
            res["upstream_feasibility_status"].as_str(),
            Some("proven_infeasible") | Some("rounded_plan_infeasible")
        ),
        "Expected strict Phase 72 infeasibility status, got: {}",
        res["upstream_feasibility_status"]
    );
    assert!(
        res["upstream_run_manifest"].is_object(),
        "Expected Phase 72 RunManifest propagated into GoalAllocationProposalResult"
    );
    assert!(
        !res["blocking_reasons"].as_array().unwrap().is_empty(),
        "Expected explicit blocking reasons explaining turnover/constraint conflict"
    );
}
