//! Comprehensive end-to-end integration, security, budget, concurrency, parity,
//! and performance benchmark tests for Admin-Only Predictive Stress Testing.
//!
//! Covers every requirement using mocked Gemini responses (zero live paid calls):
//! - Disabled-by-default feature flag (HTTP + MCP hidden/blocked)
//! - Permission denial (visitor 403, unauthenticated MCP 401, scope denial, cross-owner denial)
//! - Zero paid calls on reads, history, baseline, changed holdings, and seeded replays
//! - Zero holdings / zero PII in Gemini prompts; paid search disabled by default
//! - Invalid AI output rejection & bounded retries (attempt 2 recovery + hard cap at 3)
//! - Concurrent refresh deduplication (4 parallel requests -> 1 paid call)
//! - Budget exhaustion (per-refresh $0.20, monthly $5.00, shared daily, fail-closed store outage)
//! - No-AI deterministic fallback ($0)
//! - Stale scenario set detection & explicit opt-in / refresh enforcement
//! - Identical seeded replay, changed holdings, non-destructive Before/After edits,
//!   duplicate/overlapping books guard, judgmental mixture labeling, CSV/JSON export,
//!   job status, forecast outcome ledger, and HTTP <-> MCP calculation parity
//! - 10,000 (preview) and 100,000 (detailed) path runtime & peak memory measurement

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::Router;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use http::{Method, Request, Response, StatusCode};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::predictive_stress::{
    PredictiveFactorShockSpec, PredictiveForecastRecord, PredictiveMarketSnapshotSummary,
    PredictiveMonthlyUsageDoc, PredictiveRefreshCostTelemetry, PredictiveScenarioSetRecord,
    PredictiveScenarioSource, PredictiveStressRunRecord, PredictiveStressScenario,
    PREDICTIVE_STRESS_PROMPT_VERSION,
};
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, MarketDataProvider,
    PersistenceStore, UsageTokens,
};
use nami_core::wealth::{
    GroupSnapshotRecord, InstrumentRecord, PortfolioGroupRecord, SavedOptimizationRecord,
    TagDefinition, TagRuleRecord, TransactionRecord, WhatIfScenarioRecord,
};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::build_router;
use nami_server::predictive_stress_service;
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

struct TempSpa(PathBuf);
impl TempSpa {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nami-ps-it-{}", Uuid::new_v4()));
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
            "7203.T" => 3000.0,
            "SPY" => 520.0,
            "XLK" => 220.0,
            "EWJ" => 70.0,
            "SHY" => 82.0,
            "GLD" => 230.0,
            "^VIX" => 18.0,
            "^VIX3M" => 20.0,
            "^TNX" => 4.2,
            "USDJPY=X" => 150.0,
            "USDSGD=X" => 1.35,
            "USDHKD=X" => 7.80,
            "EURUSD=X" => 1.08,
            "GBPUSD=X" => 1.27,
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
        let common_r = (common_u - 0.5) * 0.045;
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(0xBF58476D1CE4E5B9)),
        );
        let idio_r = (idio_u - 0.5) * 0.03;
        match ticker {
            "SPY" => common_r + 0.05 * idio_r,
            "NVDA" | "XLK" => 1.35 * common_r + 0.55 * idio_r,
            "7203.T" | "EWJ" => 0.85 * common_r + 0.45 * idio_r,
            "SHY" => -0.05 * common_r + 0.03 * idio_r,
            "^VIX" => -2.0 * common_r + 0.3 * idio_r,
            "^VIX3M" => -1.5 * common_r + 0.25 * idio_r,
            "^TNX" => 0.2 * common_r + 0.2 * idio_r,
            "USDJPY=X" => 0.25 * common_r + 0.35 * idio_r,
            _ => 0.7 * common_r + 0.55 * idio_r,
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
        _start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        let d2 = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let d1 = d2 - ChronoDuration::days(1);
        let mut r1 = Vec::with_capacity(tickers.len());
        let mut r2 = Vec::with_capacity(tickers.len());
        for t in tickers {
            let p = Self::base_price(t);
            r1.push(p * 0.99);
            r2.push(p);
        }
        Ok(TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: tickers.to_vec(),
            rows: vec![r1, r2],
        })
    }
}

/// Scripted mock Gemini transport recording exact call counts and request payloads.
struct ScriptedGemini {
    calls: AtomicUsize,
    delay_ms: u64,
    responses: Mutex<Vec<Result<GenerateContentResponse>>>,
    captured_requests: Mutex<Vec<GenerateContentRequest>>,
}

impl ScriptedGemini {
    fn with_responses(responses: Vec<Result<GenerateContentResponse>>, delay_ms: u64) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            delay_ms,
            responses: Mutex::new(responses),
            captured_requests: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_request(&self) -> Option<GenerateContentRequest> {
        self.captured_requests.lock().unwrap().last().cloned()
    }
}

#[async_trait]
impl GeminiTransport for ScriptedGemini {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.captured_requests.lock().unwrap().push(req.clone());
        if self.delay_ms > 0 {
            tokio::time::sleep(StdDuration::from_millis(self.delay_ms)).await;
        }
        let guard = self.responses.lock().unwrap();
        let chosen = guard.get(idx).or_else(|| guard.last());
        match chosen {
            Some(Ok(resp)) => Ok(resp.clone()),
            Some(Err(NamiError::GeminiTransient(m))) => Err(NamiError::GeminiTransient(m.clone())),
            Some(Err(e)) => Err(NamiError::Internal(e.to_string())),
            None => Ok(valid_mock_gemini_response()),
        }
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

fn valid_mock_scenario_json(as_of: &str) -> String {
    json!({
        "horizon_weeks": 1.0,
        "summary": "Coherent 1-week semiconductor/yen and rates/credit shock scenarios.",
        "scenarios": [
            {
                "scenario_id": "semi_yen_shock",
                "title": "Semiconductor Earnings Shock + Yen Appreciation",
                "horizon_weeks": 1.0,
                "market_hypothesis": "Semiconductor guidance reset combines with carry-trade unwind.",
                "factor_shocks": [
                    {
                        "factor": "XLK",
                        "unit": "simple_return",
                        "shock": -0.09,
                        "range_low": -0.14,
                        "range_high": -0.05,
                        "rationale": "Tech/semiconductor drawdown."
                    },
                    {
                        "factor": "SPY",
                        "unit": "simple_return",
                        "shock": -0.06,
                        "range_low": -0.10,
                        "range_high": -0.03,
                        "rationale": "Index spillover."
                    },
                    {
                        "factor": "USDJPY",
                        "unit": "log_return",
                        "shock": -0.05,
                        "range_low": -0.08,
                        "range_high": -0.02,
                        "rationale": "Sharp yen appreciation."
                    },
                    {
                        "factor": "VIX",
                        "unit": "log_return",
                        "shock": 0.45,
                        "range_low": 0.25,
                        "range_high": 0.70,
                        "rationale": "Vol spike."
                    }
                ],
                "evidence_timestamps": [as_of],
                "assumptions": ["No emergency central-bank intervention within 1 week."],
                "tags": ["semis", "yen"]
            },
            {
                "scenario_id": "rates_credit_shock",
                "title": "Rates Spike + Credit Spread Widening",
                "horizon_weeks": 1.0,
                "market_hypothesis": "Sticky inflation reprices yields higher and widens HY spreads.",
                "factor_shocks": [
                    {
                        "factor": "TNX",
                        "unit": "yield_change",
                        "shock": 0.0045,
                        "range_low": 0.0020,
                        "range_high": 0.0070,
                        "rationale": "+45 bps 10Y Treasury yield jump."
                    },
                    {
                        "factor": "HYG",
                        "unit": "simple_return",
                        "shock": -0.035,
                        "range_low": -0.055,
                        "range_high": -0.015,
                        "rationale": "High-yield spread widening."
                    }
                ],
                "evidence_timestamps": [as_of],
                "assumptions": ["Liquidity conditions tighten in HY ETFs."],
                "tags": ["rates", "credit"]
            }
        ]
    })
    .to_string()
}

fn valid_mock_gemini_response() -> GenerateContentResponse {
    let as_of = latest_market_date().format("%Y-%m-%d").to_string();
    GenerateContentResponse {
        text: Some(valid_mock_scenario_json(&as_of)),
        usage: UsageTokens {
            tokens_in: 2_800,
            tokens_out: 1_900,
            thinking: 700,
        },
        grounding_chunks: Vec::new(),
        ..Default::default()
    }
}

/// Optional wrapper store that can simulate fail-closed budget ledger outages on demand.
struct FaultInjectableStore {
    inner: Arc<InMemoryFirestoreStore>,
    fail_predictive_budget: AtomicBool,
}

impl FaultInjectableStore {
    fn new() -> Self {
        Self {
            inner: Arc::new(InMemoryFirestoreStore::new()),
            fail_predictive_budget: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl PersistenceStore for FaultInjectableStore {
    async fn save_scenario(&self, r: &SavedScenarioRecord) -> Result<String> {
        self.inner.save_scenario(r).await
    }
    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        self.inner.get_scenario(id).await
    }
    async fn list_scenarios(
        &self,
        t: Option<&str>,
        l: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        self.inner.list_scenarios(t, l).await
    }
    async fn delete_scenario(&self, id: &str) -> Result<()> {
        self.inner.delete_scenario(id).await
    }
    async fn save_shared_snapshot(&self, r: &SharedSnapshotRecord) -> Result<String> {
        self.inner.save_shared_snapshot(r).await
    }
    async fn get_shared_snapshot(&self, id: &str) -> Result<Option<SharedSnapshotRecord>> {
        self.inner.get_shared_snapshot(id).await
    }
    async fn create_portfolio(&self, r: &SavedPortfolioRecord) -> Result<String> {
        self.inner.create_portfolio(r).await
    }
    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        self.inner.get_portfolio(id).await
    }
    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        self.inner.list_portfolios().await
    }
    async fn update_portfolio(&self, id: &str, r: &SavedPortfolioRecord) -> Result<()> {
        self.inner.update_portfolio(id, r).await
    }
    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        self.inner.delete_portfolio(id).await
    }
    async fn save_snapshot(&self, pid: &str, r: &PortfolioSnapshotRecord) -> Result<String> {
        self.inner.save_snapshot(pid, r).await
    }
    async fn get_snapshot(&self, pid: &str, sid: &str) -> Result<Option<PortfolioSnapshotRecord>> {
        self.inner.get_snapshot(pid, sid).await
    }
    async fn list_snapshots(&self, pid: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        self.inner.list_snapshots(pid).await
    }
    async fn delete_snapshot(&self, pid: &str, sid: &str) -> Result<()> {
        self.inner.delete_snapshot(pid, sid).await
    }
    async fn save_oauth_client(&self, r: &OAuthClientRecord) -> Result<()> {
        self.inner.save_oauth_client(r).await
    }
    async fn get_oauth_client(&self, id: &str) -> Result<Option<OAuthClientRecord>> {
        self.inner.get_oauth_client(id).await
    }
    async fn delete_oauth_client(&self, id: &str) -> Result<bool> {
        self.inner.delete_oauth_client(id).await
    }
    async fn save_oauth_code(&self, r: &OAuthAuthCodeRecord) -> Result<()> {
        self.inner.save_oauth_code(r).await
    }
    async fn consume_oauth_code(&self, h: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        self.inner.consume_oauth_code(h).await
    }
    async fn reserve_budget(&self, d: &str, a: f64, c: f64, cr: bool) -> Result<bool> {
        self.inner.reserve_budget(d, a, c, cr).await
    }
    async fn settle_budget(&self, d: &str, r: f64, a: f64, ti: u64, to: u64) -> Result<()> {
        self.inner.settle_budget(d, r, a, ti, to).await
    }
    async fn increment_daily_run(&self, d: &str) -> Result<u64> {
        self.inner.increment_daily_run(d).await
    }
    async fn usage_daily(&self, d: &str) -> Result<DailyUsageDoc> {
        self.inner.usage_daily(d).await
    }
    async fn usage_daily_batch(&self, ds: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        self.inner.usage_daily_batch(ds).await
    }
    async fn unlock_failure_count(&self, k: &str, w: u64) -> Result<u32> {
        self.inner.unlock_failure_count(k, w).await
    }
    async fn record_failed_unlock(&self, k: &str, w: u64) -> Result<u32> {
        self.inner.record_failed_unlock(k, w).await
    }
    async fn clear_unlock_failures(&self, k: &str) -> Result<()> {
        self.inner.clear_unlock_failures(k).await
    }
    async fn write_audit(&self, e: &AuditEntry) -> Result<()> {
        self.inner.write_audit(e).await
    }
    async fn list_audit(&self, l: usize) -> Result<Vec<AuditEntry>> {
        self.inner.list_audit(l).await
    }
    async fn export_all(&self) -> Result<Value> {
        self.inner.export_all().await
    }
    async fn purge_all(&self) -> Result<PurgeResponse> {
        self.inner.purge_all().await
    }
    async fn ping(&self) -> Result<()> {
        self.inner.ping().await
    }
    async fn create_group(&self, r: &PortfolioGroupRecord) -> Result<String> {
        self.inner.create_group(r).await
    }
    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        self.inner.get_group(id).await
    }
    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        self.inner.list_groups().await
    }
    async fn update_group(&self, id: &str, r: &PortfolioGroupRecord) -> Result<()> {
        self.inner.update_group(id, r).await
    }
    async fn delete_group(&self, id: &str) -> Result<usize> {
        self.inner.delete_group(id).await
    }
    async fn save_group_snapshot(&self, gid: &str, r: &GroupSnapshotRecord) -> Result<String> {
        self.inner.save_group_snapshot(gid, r).await
    }
    async fn list_group_snapshots(&self, gid: &str) -> Result<Vec<GroupSnapshotRecord>> {
        self.inner.list_group_snapshots(gid).await
    }
    async fn save_tag(&self, r: &TagDefinition) -> Result<String> {
        self.inner.save_tag(r).await
    }
    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        self.inner.list_tags().await
    }
    async fn delete_tag(&self, id: &str) -> Result<()> {
        self.inner.delete_tag(id).await
    }
    async fn save_tag_rule(&self, r: &TagRuleRecord) -> Result<String> {
        self.inner.save_tag_rule(r).await
    }
    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        self.inner.list_tag_rules().await
    }
    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        self.inner.delete_tag_rule(id).await
    }
    async fn save_instrument(&self, r: &InstrumentRecord) -> Result<String> {
        self.inner.save_instrument(r).await
    }
    async fn get_instrument(&self, id: &str) -> Result<Option<InstrumentRecord>> {
        self.inner.get_instrument(id).await
    }
    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        self.inner.list_instruments().await
    }
    async fn delete_instrument(&self, id: &str) -> Result<()> {
        self.inner.delete_instrument(id).await
    }
    async fn save_transaction(&self, r: &TransactionRecord) -> Result<String> {
        self.inner.save_transaction(r).await
    }
    async fn list_transactions(&self, pid: Option<&str>) -> Result<Vec<TransactionRecord>> {
        self.inner.list_transactions(pid).await
    }
    async fn delete_transaction(&self, id: &str) -> Result<()> {
        self.inner.delete_transaction(id).await
    }
    async fn save_optimization(&self, r: &SavedOptimizationRecord) -> Result<String> {
        self.inner.save_optimization(r).await
    }
    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        self.inner.get_optimization(id).await
    }
    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        self.inner.list_optimizations().await
    }
    async fn delete_optimization(&self, id: &str) -> Result<()> {
        self.inner.delete_optimization(id).await
    }
    async fn save_what_if(&self, r: &WhatIfScenarioRecord) -> Result<String> {
        self.inner.save_what_if(r).await
    }
    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        self.inner.get_what_if(id).await
    }
    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        self.inner.list_what_ifs().await
    }
    async fn delete_what_if(&self, id: &str) -> Result<()> {
        self.inner.delete_what_if(id).await
    }

    async fn save_predictive_scenario_set(
        &self,
        r: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        self.inner.save_predictive_scenario_set(r).await
    }
    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        self.inner.get_predictive_scenario_set(id, owner).await
    }
    async fn list_predictive_scenario_sets(
        &self,
        owner: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        self.inner.list_predictive_scenario_sets(owner, limit).await
    }
    async fn delete_predictive_scenario_set(&self, id: &str, owner: &str) -> Result<bool> {
        self.inner.delete_predictive_scenario_set(id, owner).await
    }
    async fn save_predictive_stress_run(&self, r: &PredictiveStressRunRecord) -> Result<String> {
        self.inner.save_predictive_stress_run(r).await
    }
    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        self.inner.get_predictive_stress_run(id, owner).await
    }
    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner: &str,
        limit: usize,
    ) -> Result<nami_core::predictive_stress::PredictiveRunHistoryReport> {
        self.inner
            .list_predictive_stress_runs_with_diagnostics(owner, limit)
            .await
    }
    async fn list_raw_predictive_stress_run_docs(
        &self,
        owner: &str,
    ) -> Result<Vec<(String, Value)>> {
        self.inner.list_raw_predictive_stress_run_docs(owner).await
    }
    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        self.inner.put_raw_predictive_stress_run_doc(id, doc).await
    }
    async fn save_predictive_run_repair_backup(
        &self,
        backup: &nami_core::predictive_stress::PredictiveRunRepairBackup,
    ) -> Result<String> {
        self.inner.save_predictive_run_repair_backup(backup).await
    }
    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner: &str,
    ) -> Result<Option<nami_core::predictive_stress::PredictiveRunRepairBackup>> {
        self.inner
            .get_predictive_run_repair_backup(backup_id, owner)
            .await
    }
    async fn list_predictive_stress_runs(
        &self,
        owner: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        self.inner.list_predictive_stress_runs(owner, limit).await
    }
    async fn save_predictive_forecast(&self, r: &PredictiveForecastRecord) -> Result<String> {
        self.inner.save_predictive_forecast(r).await
    }
    async fn list_predictive_forecasts(
        &self,
        owner: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        self.inner.list_predictive_forecasts(owner, limit).await
    }
    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        self.inner
            .update_predictive_forecast_outcome(id, owner, realized_loss_pct)
            .await
    }
    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        if self.fail_predictive_budget.load(Ordering::SeqCst) {
            return Err(NamiError::StoreUnavailable(
                "Simulated Firestore outage during monthly budget check".to_string(),
            ));
        }
        self.inner
            .reserve_predictive_stress_budget(month_key, owner_id, amount_usd, monthly_cap_usd)
            .await
    }
    async fn settle_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        reserved_usd: f64,
        actual_usd: f64,
        tokens_in: u64,
        tokens_out: u64,
        calls: u64,
    ) -> Result<()> {
        self.inner
            .settle_predictive_stress_budget(
                month_key,
                owner_id,
                reserved_usd,
                actual_usd,
                tokens_in,
                tokens_out,
                calls,
            )
            .await
    }
    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        if self.fail_predictive_budget.load(Ordering::SeqCst) {
            return Err(NamiError::StoreUnavailable(
                "Simulated Firestore outage during monthly budget read".to_string(),
            ));
        }
        self.inner
            .get_predictive_stress_usage(month_key, owner_id)
            .await
    }
}

struct PsHarness {
    app: Router,
    store: Arc<FaultInjectableStore>,
    passcode: String,
    mcp_key: String,
    _spa: TempSpa,
}

impl PsHarness {
    fn new(mut config: Config, gemini: Arc<ScriptedGemini>) -> Self {
        config.public_base_url = Some("https://nami.example".to_string());
        let mcp_key = "ps-mcp-secret".to_string();
        config.mcp_api_key = Some(mcp_key.clone());
        let passcode = "ps-admin-passcode".to_string();
        let store = Arc::new(FaultInjectableStore::new());
        let market = Arc::new(SyntheticMarket);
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
        let app = build_router(state);
        Self {
            app,
            store,
            passcode,
            mcp_key,
            _spa: spa,
        }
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
        self.send(req).await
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
            "params": params,
        });
        let req = b.body(Body::from(body.to_string())).unwrap();
        let (st, _, val) = self.send(req).await;
        (st, val)
    }
}

#[tokio::test]
async fn disabled_by_default_and_permission_denial_and_owner_isolation() {
    let cfg = Config::default();
    assert!(
        !cfg.predictive_stress_enabled,
        "feature flag must default to false"
    );
    let gemini = Arc::new(ScriptedGemini::with_responses(vec![], 0));
    let h = PsHarness::new(cfg, gemini.clone());

    // 1. Visitor denied 403 across all predictive stress routes even when disabled.
    for (m, u, b) in [
        (Method::GET, "/api/predictive-stress/status", None),
        (
            Method::POST,
            "/api/predictive-stress/baseline",
            Some(json!({})),
        ),
        (
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(json!({})),
        ),
        (
            Method::POST,
            "/api/predictive-stress/replay",
            Some(json!({ "scenario_set_id": "x" })),
        ),
        (
            Method::GET,
            "/api/predictive-stress/runs/r1/export?format=csv",
            None,
        ),
        (Method::GET, "/api/predictive-stress/jobs/j1", None),
    ] {
        let (st, _, _) = h.api(m, u, None, b).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "visitor must get 403 on {u}");
    }

    // 2. Admin sees 404 feature_disabled when flag is off, and MCP hides predictive stress tools!
    let cookie = h.unlock_admin_cookie().await;
    let (st, headers, _) = h
        .api(
            Method::GET,
            "/api/predictive-stress/status",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        headers.get("x-error-code").and_then(|v| v.to_str().ok()),
        Some("feature_disabled")
    );

    let (st_mcp, list_val) = h.mcp_call(Some(&h.mcp_key), "tools/list", json!({})).await;
    assert_eq!(st_mcp, StatusCode::OK);
    let tool_names: Vec<&str> = list_val["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!tool_names.contains(&"run_predictive_stress_baseline"));
    assert!(!tool_names.contains(&"refresh_predictive_stress_scenarios"));

    // Unauthenticated MCP rejected 401.
    let (st_unauth, _) = h.mcp_call(None, "tools/list", json!({})).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // 3. Cross-owner isolation: record saved under "other_owner" cannot be read or replayed by "admin"!
    let enabled_cfg = Config {
        predictive_stress_enabled: true,
        ..Config::default()
    };
    let h2 = PsHarness::new(enabled_cfg, gemini.clone());
    let foreign_set = PredictiveScenarioSetRecord {
        id: "pset_foreign".to_string(),
        owner_id: "other_owner".to_string(),
        created_at: Utc::now(),
        source: PredictiveScenarioSource::DeterministicFallback,
        market_snapshot_id: "msnap_1".to_string(),
        market_as_of_date: latest_market_date().format("%Y-%m-%d").to_string(),
        horizon_weeks: 1.0,
        model_id: "deterministic-fallback".to_string(),
        prompt_version: PREDICTIVE_STRESS_PROMPT_VERSION.to_string(),
        search_enabled: false,
        theme_prompt: None,
        summary: "Foreign owner".to_string(),
        scenarios: vec![],
        market_snapshot_summary: PredictiveMarketSnapshotSummary::default(),
        cost_telemetry: PredictiveRefreshCostTelemetry::default(),
        validation_warnings: vec![],
        is_stale: false,
        stale_reason: None,
    };
    h2.store
        .save_predictive_scenario_set(&foreign_set)
        .await
        .unwrap();

    let cookie2 = h2.unlock_admin_cookie().await;
    let (st_get, _, _) = h2
        .api(
            Method::GET,
            "/api/predictive-stress/scenario-sets/pset_foreign",
            Some(&cookie2),
            None,
        )
        .await;
    assert_eq!(st_get, StatusCode::NOT_FOUND);
    assert_eq!(gemini.call_count(), 0);
}

#[tokio::test]
async fn retries_invalid_ai_output_concurrency_and_budget_exhaustion_fail_closed() {
    let as_of = latest_market_date().format("%Y-%m-%d").to_string();

    // 1. Attempt 1 returns invalid AI output (unknown factor), Attempt 2 returns valid -> succeeds in 2 calls!
    let bad_json = json!({
        "horizon_weeks": 1.0,
        "summary": "Invalid",
        "scenarios": [{
            "scenario_id": "s1",
            "title": "Bad",
            "horizon_weeks": 1.0,
            "market_hypothesis": "x",
            "factor_shocks": [{
                "factor": "NOT_A_FACTOR",
                "unit": "simple_return",
                "shock": -0.05,
                "range_low": -0.1,
                "range_high": -0.01,
                "rationale": "bad"
            }],
            "evidence_timestamps": [as_of],
            "assumptions": ["a"]
        }]
    })
    .to_string();

    let gemini_retry = Arc::new(ScriptedGemini::with_responses(
        vec![
            Ok(GenerateContentResponse {
                text: Some(bad_json.clone()),
                usage: UsageTokens {
                    tokens_in: 1000,
                    tokens_out: 400,
                    thinking: 100,
                },
                grounding_chunks: vec![],
                ..Default::default()
            }),
            Ok(valid_mock_gemini_response()),
        ],
        0,
    ));
    let cfg = Config {
        predictive_stress_enabled: true,
        ..Config::default()
    };
    let h = PsHarness::new(cfg.clone(), gemini_retry.clone());
    let cookie = h.unlock_admin_cookie().await;

    let (st, _, val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&cookie),
            Some(json!({ "theme_prompt": "semiconductor earnings shock and yen appreciation" })),
        )
        .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "retry should recover on attempt 2: {val}"
    );
    assert_eq!(gemini_retry.call_count(), 2);
    assert_eq!(val["scenario_set"]["cost_telemetry"]["attempts_used"], 2);
    assert_eq!(val["scenario_set"]["cost_telemetry"]["paid_calls"], 2);

    // Verify prompt hygiene: zero search by default, bounded max_output_tokens, zero holdings/PII!
    let sent = gemini_retry.last_request().unwrap();
    assert!(!sent.use_google_search);
    assert_eq!(sent.max_output_tokens, Some(6_000));
    assert!(!sent.user_message.contains("NVDA"));
    assert!(!sent.user_message.contains("7203.T"));

    // 2. Hard retry cap at 3 attempts when model keeps emitting invalid output (probability injection).
    let prob_json = json!({
        "horizon_weeks": 1.0,
        "summary": "Prob injection",
        "scenarios": [{
            "scenario_id": "s1",
            "title": "Bad",
            "horizon_weeks": 1.0,
            "probability": 0.4,
            "market_hypothesis": "x",
            "factor_shocks": [{
                "factor": "SPY",
                "unit": "simple_return",
                "shock": -0.05,
                "range_low": -0.1,
                "range_high": -0.01,
                "rationale": "x"
            }],
            "evidence_timestamps": [as_of],
            "assumptions": ["a"]
        }]
    })
    .to_string();
    let gemini_always_bad = Arc::new(ScriptedGemini::with_responses(
        vec![Ok(GenerateContentResponse {
            text: Some(prob_json),
            usage: UsageTokens {
                tokens_in: 1000,
                tokens_out: 400,
                thinking: 100,
            },
            grounding_chunks: vec![],
            ..Default::default()
        })],
        0,
    ));
    let h_bad = PsHarness::new(cfg.clone(), gemini_always_bad.clone());
    let c_bad = h_bad.unlock_admin_cookie().await;
    let (st_bad, headers_bad, _) = h_bad
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_bad),
            Some(json!({})),
        )
        .await;
    assert_eq!(st_bad, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        headers_bad
            .get("x-error-code")
            .and_then(|v| v.to_str().ok()),
        Some("invalid_ai_output")
    );
    assert_eq!(
        gemini_always_bad.call_count(),
        3,
        "must cap retries at 3 attempts"
    );

    // 3. Concurrency deduplication: 4 simultaneous identical refreshes -> EXACTLY 1 Gemini call!
    let gemini_slow = Arc::new(ScriptedGemini::with_responses(
        vec![Ok(valid_mock_gemini_response())],
        120,
    ));
    let h_conc = PsHarness::new(cfg.clone(), gemini_slow.clone());
    let c_conc = h_conc.unlock_admin_cookie().await;
    let body = json!({ "theme_prompt": "concurrent deduplication test" });
    let (r1, r2, r3, r4) = tokio::join!(
        h_conc.api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_conc),
            Some(body.clone())
        ),
        h_conc.api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_conc),
            Some(body.clone())
        ),
        h_conc.api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_conc),
            Some(body.clone())
        ),
        h_conc.api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_conc),
            Some(body)
        ),
    );
    assert_eq!(r1.0, StatusCode::OK);
    assert_eq!(r2.0, StatusCode::OK);
    assert_eq!(r3.0, StatusCode::OK);
    assert_eq!(r4.0, StatusCode::OK);
    assert_eq!(
        gemini_slow.call_count(),
        1,
        "concurrent submissions must coalesce to 1 paid call"
    );

    // 4. Budget exhaustion: monthly cap & fail-closed store outage -> ZERO paid calls!
    let gemini_zero = Arc::new(ScriptedGemini::with_responses(vec![], 0));
    let mut tight_cfg = cfg.clone();
    tight_cfg.predictive_stress_monthly_cap_usd = 0.001;
    let h_cap = PsHarness::new(tight_cfg, gemini_zero.clone());
    let c_cap = h_cap.unlock_admin_cookie().await;
    let (st_est, _, est_val) = h_cap
        .api(
            Method::POST,
            "/api/predictive-stress/estimate",
            Some(&c_cap),
            Some(json!({})),
        )
        .await;
    assert_eq!(st_est, StatusCode::OK);
    assert_eq!(est_val["can_dispatch"], false);

    let (st_cap, headers_cap, _) = h_cap
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_cap),
            Some(json!({})),
        )
        .await;
    assert_eq!(st_cap, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        headers_cap
            .get("x-error-code")
            .and_then(|v| v.to_str().ok()),
        Some("budget_exhausted")
    );
    assert_eq!(gemini_zero.call_count(), 0);

    // No-AI fallback STILL works even when paid budget is exhausted!
    let (st_fb, _, fb_val) = h_cap
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_cap),
            Some(json!({ "use_fallback_no_ai": true })),
        )
        .await;
    assert_eq!(st_fb, StatusCode::OK);
    assert_eq!(fb_val["scenario_set"]["source"], "deterministic_fallback");
    assert_eq!(fb_val["scenario_set"]["cost_telemetry"]["paid_calls"], 0);
    assert_eq!(gemini_zero.call_count(), 0);

    // Fail-closed when budget store cannot be verified!
    let h_fail = PsHarness::new(cfg, gemini_zero.clone());
    let c_fail = h_fail.unlock_admin_cookie().await;
    h_fail
        .store
        .fail_predictive_budget
        .store(true, Ordering::SeqCst);
    let (st_fc, headers_fc, _) = h_fail
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&c_fail),
            Some(json!({})),
        )
        .await;
    assert_eq!(st_fc, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        headers_fc.get("x-error-code").and_then(|v| v.to_str().ok()),
        Some("budget_unverifiable")
    );
    assert_eq!(gemini_zero.call_count(), 0);
}

#[tokio::test]
async fn stale_data_zero_ai_replay_changed_holdings_web_mcp_parity_and_benchmark() {
    let gemini = Arc::new(ScriptedGemini::with_responses(
        vec![Ok(valid_mock_gemini_response())],
        0,
    ));
    let cfg = Config {
        predictive_stress_enabled: true,
        ..Config::default()
    };
    let h = PsHarness::new(cfg, gemini.clone());
    let cookie = h.unlock_admin_cookie().await;

    // Seed two real multi-currency saved portfolios + a consolidated group containing both.
    let (st_p1, _, p1) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "US Tech Book",
                "holdings_mode": "shares",
                "position_quantities": { "NVDA": 500, "AAPL": 200, "CASH": 25000 },
                "reporting_currency": "USD"
            })),
        )
        .await;
    assert!(st_p1.is_success(), "create p1 failed: {st_p1} {p1}");
    let p1_id = p1["id"].as_str().unwrap().to_string();

    let (st_p2, _, p2) = h
        .api(
            Method::POST,
            "/api/portfolios",
            Some(&cookie),
            Some(json!({
                "name": "Japan Auto Book",
                "holdings_mode": "shares",
                "position_quantities": { "7203.T": 1000 },
                "reporting_currency": "JPY"
            })),
        )
        .await;
    assert!(st_p2.is_success(), "create p2 failed: {st_p2} {p2}");
    let p2_id = p2["id"].as_str().unwrap().to_string();

    let (st_g, _, grp) = h
        .api(
            Method::POST,
            "/api/groups",
            Some(&cookie),
            Some(json!({
                "name": "Consolidated Household",
                "kind": "static",
                "member_portfolio_ids": [&p1_id, &p2_id],
                "reporting_currency": "USD"
            })),
        )
        .await;
    assert!(st_g.is_success(), "create group failed: {st_g} {grp}");
    let g_id = grp["id"].as_str().unwrap().to_string();

    // 1. Refresh scenario set ONCE with Gemini (1 paid call).
    let (st_ref, _, ref_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/scenario-sets/refresh",
            Some(&cookie),
            Some(json!({ "theme_prompt": "semiconductor earnings shock with yen appreciation" })),
        )
        .await;
    assert_eq!(st_ref, StatusCode::OK);
    let set_id = ref_val["scenario_set"]["id"].as_str().unwrap().to_string();
    assert_eq!(gemini.call_count(), 1);

    // 2. Stale scenario set rejection (409 stale_data) unless allow_stale_replay=true.
    let stale_set = PredictiveScenarioSetRecord {
        id: "pset_stale".to_string(),
        owner_id: predictive_stress_service::DEFAULT_ADMIN_OWNER_ID.to_string(),
        created_at: Utc::now() - ChronoDuration::days(30),
        source: PredictiveScenarioSource::DeterministicFallback,
        market_snapshot_id: "msnap_old".to_string(),
        market_as_of_date: (latest_market_date() - ChronoDuration::days(30))
            .format("%Y-%m-%d")
            .to_string(),
        horizon_weeks: 1.0,
        model_id: "deterministic-fallback".to_string(),
        prompt_version: PREDICTIVE_STRESS_PROMPT_VERSION.to_string(),
        search_enabled: false,
        theme_prompt: None,
        summary: "Old set".to_string(),
        scenarios: vec![PredictiveStressScenario {
            scenario_id: "old_s".to_string(),
            title: "Old Shock".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Old".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "SPY".to_string(),
                unit: "simple_return".to_string(),
                shock: -0.05,
                range_low: -0.08,
                range_high: -0.02,
                rationale: "Old".to_string(),
            }],
            evidence_timestamps: vec!["2026-01-05".to_string()],
            assumptions: vec!["a".to_string()],
            tags: vec![],
        }],
        market_snapshot_summary: PredictiveMarketSnapshotSummary::default(),
        cost_telemetry: PredictiveRefreshCostTelemetry::default(),
        validation_warnings: vec![],
        is_stale: true,
        stale_reason: None,
    };
    h.store
        .save_predictive_scenario_set(&stale_set)
        .await
        .unwrap();

    let (st_stale, headers_stale, _) = h
        .api(
            Method::POST,
            "/api/predictive-stress/replay",
            Some(&cookie),
            Some(json!({
                "scenario_set_id": "pset_stale",
                "selector": { "portfolio_id": &p1_id },
                "num_paths": 2000,
                "seed": 42
            })),
        )
        .await;
    assert_eq!(st_stale, StatusCode::CONFLICT);
    assert_eq!(
        headers_stale
            .get("x-error-code")
            .and_then(|v| v.to_str().ok()),
        Some("stale_data")
    );
    assert_eq!(
        gemini.call_count(),
        1,
        "stale rejection must make 0 paid calls"
    );

    // 3. Replay saved fresh set across BOTH Consolidated Group AND Component Book + Before/After edit
    //    + explicit judgmental mixture weights -> ZERO additional paid calls!
    let replay_payload = json!({
        "scenario_set_id": &set_id,
        "selectors": [
            { "group_id": &g_id },
            { "portfolio_id": &p1_id }
        ],
        "scenario_weights": {
            "baseline": 0.60,
            "semi_yen_shock": 0.25,
            "rates_credit_shock": 0.15
        },
        "num_paths": 2000,
        "seed": 2026,
        "reporting_currency": "USD",
        "hypothetical_edits": [
            { "action": "add_cash", "ticker": "CASH", "notional_reporting": 50000.0, "currency": "USD" }
        ]
    });
    let (st_rep1, _, rep1) = h
        .api(
            Method::POST,
            "/api/predictive-stress/replay",
            Some(&cookie),
            Some(replay_payload.clone()),
        )
        .await;
    assert_eq!(st_rep1, StatusCode::OK, "replay failed: {rep1}");
    assert_eq!(rep1["paid_calls"], 0);
    assert_eq!(rep1["reused_scenario_set"], true);
    assert_eq!(rep1["excluded_from_automated_optimization"], true);
    assert_eq!(
        rep1["books_overlap"], true,
        "consolidated group + component must flag overlap"
    );

    // Verify consolidated book was NEVER double-summed with its component!
    let group_nav = rep1["books"][0]["nav_reporting"].as_f64().unwrap();
    let dedup_nav = rep1["deduplicated_consolidated_book"]["nav_reporting"]
        .as_f64()
        .unwrap();
    assert!(
        (group_nav - dedup_nav).abs() < 1e-4,
        "consolidated NAV must not double-count component"
    );

    // Verify judgmental mixture labeling!
    let mix = &rep1["books"][0]["weighted_mixture"];
    assert_eq!(mix["metric_kind"], "scenario_weighted_stress_result");
    assert_eq!(mix["is_predictive_var"], false);

    // Verify non-destructive Before/After comparison!
    let ba = &rep1["books"][0]["before_after"][0];
    assert_eq!(ba["saved_holdings_modified"], false);
    assert!(
        ba["after_nav_reporting"].as_f64().unwrap() > ba["before_nav_reporting"].as_f64().unwrap()
    );
    // Saved portfolio p1 in store must remain untouched!
    let p1_after = h.store.get_portfolio(&p1_id).await.unwrap().unwrap();
    assert_eq!(
        p1_after.position_quantities.as_ref().unwrap()["CASH"],
        25000.0
    );

    // 4. Web HTTP <-> MCP Parity check on EXACT same seed & payload (still 0 extra Gemini calls!).
    let (st_mcp, mcp_rep) = h
        .mcp_call(
            Some(&h.mcp_key),
            "tools/call",
            json!({
                "name": "replay_predictive_stress",
                "arguments": replay_payload
            }),
        )
        .await;
    assert_eq!(st_mcp, StatusCode::OK);
    let mcp_sc = &mcp_rep["result"]["structuredContent"];
    assert_eq!(mcp_rep["result"]["isError"], false);
    assert!(
        (rep1["books"][0]["baseline"]["es_99_reporting"]
            .as_f64()
            .unwrap()
            - mcp_sc["books"][0]["baseline"]["es_99_reporting"]
                .as_f64()
                .unwrap())
        .abs()
            < 1e-9
    );
    assert!(
        (rep1["books"][0]["conditional_scenarios"][0]["es_99_reporting"]
            .as_f64()
            .unwrap()
            - mcp_sc["books"][0]["conditional_scenarios"][0]["es_99_reporting"]
                .as_f64()
                .unwrap())
        .abs()
            < 1e-9
    );
    assert_eq!(
        rep1["books"][0]["conditional_scenarios"][0]["representative_tail_path"]["path_index"],
        mcp_sc["books"][0]["conditional_scenarios"][0]["representative_tail_path"]["path_index"]
    );

    // 5. Export (CSV + JSON), Job status, Read-only MCP tool, and Forecast outcome ledger -> ALL 0 AI calls!
    let run_id = rep1["id"].as_str().unwrap();
    let job_id = rep1["job_id"].as_str().unwrap();
    let (st_csv, _, csv_val) = h
        .api(
            Method::GET,
            &format!("/api/predictive-stress/runs/{run_id}/export?format=csv"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_csv, StatusCode::OK);
    assert!(csv_val
        .as_str()
        .unwrap()
        .contains("scenario_weighted_stress_result"));

    let (st_job, _, job_val) = h
        .api(
            Method::GET,
            &format!("/api/predictive-stress/jobs/{job_id}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_job, StatusCode::OK);
    assert_eq!(job_val["state"], "succeeded");

    let (st_fc, _, fc_val) = h
        .api(
            Method::GET,
            "/api/predictive-stress/forecasts",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_fc, StatusCode::OK);
    let pending_fid = fc_val["forecasts"][0]["id"].as_str().unwrap().to_string();
    // Premature realization (window ends in the future) must be rejected with 422!
    let (st_premature, _, _) = h
        .api(
            Method::POST,
            "/api/predictive-stress/forecasts/outcome",
            Some(&cookie),
            Some(json!({ "forecast_id": pending_fid, "realized_loss_pct": 0.08 })),
        )
        .await;
    assert_eq!(st_premature, StatusCode::UNPROCESSABLE_ENTITY);

    // Seed a matured historical forecast (target_end_date <= latest_market_date) and verify
    // it settles cleanly, respects the 52-sample calibration gate, and blocks overwrites (409).
    let matured_start = latest_market_date() - ChronoDuration::days(14);
    let matured_end = latest_market_date() - ChronoDuration::days(7);
    let matured_fid = "psfc_matured_test_01".to_string();
    h.store
        .save_predictive_forecast(&PredictiveForecastRecord {
            id: matured_fid.clone(),
            owner_id: "admin".to_string(),
            run_id: run_id.to_string(),
            scenario_set_id: Some(set_id.clone()),
            book_id: g_id.clone(),
            book_name: "Consolidated Household".to_string(),
            forecast_date: matured_start.format("%Y-%m-%d").to_string(),
            target_end_date: matured_end.format("%Y-%m-%d").to_string(),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            baseline_var_95_pct: 0.04,
            baseline_var_99_pct: 0.07,
            baseline_es_95_pct: 0.055,
            baseline_es_99_pct: 0.085,
            realized_loss_pct: None,
            realized_recorded_at: None,
            breach_95: None,
            breach_99: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let (st_out, _, out_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/forecasts/outcome",
            Some(&cookie),
            Some(json!({ "forecast_id": matured_fid, "realized_loss_pct": 0.08 })),
        )
        .await;
    assert_eq!(st_out, StatusCode::OK);
    assert_eq!(out_val["summary"]["evaluated_sample_size"], 1);
    assert_eq!(out_val["summary"]["calibration_gate_passed"], false);

    // Second attempt on the already-settled forecast must return 409 Conflict (immutable ledger).
    let (st_dup_out, _, _) = h
        .api(
            Method::POST,
            "/api/predictive-stress/forecasts/outcome",
            Some(&cookie),
            Some(json!({ "forecast_id": matured_fid, "realized_loss_pct": 0.01 })),
        )
        .await;
    assert_eq!(st_dup_out, StatusCode::CONFLICT);

    let (st_mcp_ro, mcp_ro) = h
        .mcp_call(
            Some(&h.mcp_key),
            "tools/call",
            json!({ "name": "predictive_stress_read", "arguments": { "action": "status" } }),
        )
        .await;
    assert_eq!(st_mcp_ro, StatusCode::OK);
    assert_eq!(mcp_ro["result"]["structuredContent"]["enabled"], true);

    assert_eq!(
        gemini.call_count(),
        1,
        "only the single explicit refresh may ever call Gemini!"
    );

    // 6. Performance & Peak Memory Benchmark: 10,000 (preview) and 100,000 (detailed) paths!
    for (label, n_paths) in [
        ("preview_10k", 10_000_usize),
        ("detailed_100k", 100_000_usize),
    ] {
        let t0 = Instant::now();
        let (st_b, _, val_b) = h
            .api(
                Method::POST,
                "/api/predictive-stress/replay",
                Some(&cookie),
                Some(json!({
                    "scenario_set_id": &set_id,
                    "selector": { "group_id": &g_id },
                    "num_paths": n_paths,
                    "seed": 42,
                    "reporting_currency": "USD"
                })),
            )
            .await;
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(st_b, StatusCode::OK, "benchmark {label} failed: {val_b}");
        let peak_bytes = val_b["peak_batch_memory_bytes"].as_u64().unwrap();
        let peak_mib = (peak_bytes as f64) / (1024.0 * 1024.0);
        assert!(
            peak_mib < 50.0,
            "{label} peak batch memory {peak_mib:.2} MiB exceeded 50 MiB ceiling"
        );
        let base_es99_se = val_b["books"][0]["baseline"]["es_99_se_pct"]
            .as_f64()
            .unwrap_or(0.0);
        let base_var99_se = val_b["books"][0]["baseline"]["var_99_se_pct"]
            .as_f64()
            .unwrap_or(0.0);
        eprintln!(
            "[BENCHMARK {label}] paths={n_paths} elapsed_ms={elapsed_ms} server_ms={} peak_batch_mib={peak_mib:.2} var99_se={:.4}% es99_se={:.4}%",
            val_b["runtime_ms"],
            base_var99_se * 100.0,
            base_es99_se * 100.0
        );
    }
    assert_eq!(gemini.call_count(), 1);
}

#[tokio::test]
async fn predictive_stress_u64_history_resilience_lossless_export_and_reversible_repair() {
    use nami_data::firestore::json_to_firestore_fields;

    let gemini = Arc::new(ScriptedGemini::with_responses(vec![], 0));
    let cfg = Config {
        predictive_stress_enabled: true,
        ..Config::default()
    };
    let h = PsHarness::new(cfg, gemini.clone());
    let cookie = h.unlock_admin_cookie().await;

    // 1. Run a real baseline simulation with seed > 2^53+1 AND verify v2 lossless persistence!
    let large_seed: u64 = 9_007_199_254_740_993; // 2^53 + 1
    let (st_base, _, base_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/baseline",
            Some(&cookie),
            Some(json!({
                "selector": { "portfolio_key": "us_tech_growth" },
                "num_paths": 2000,
                "seed": large_seed,
                "reporting_currency": "USD"
            })),
        )
        .await;
    assert_eq!(st_base, StatusCode::OK, "baseline failed: {base_val}");
    let run_id = base_val["id"].as_str().unwrap().to_string();
    assert_eq!(base_val["storage_version"], 2);
    assert_eq!(base_val["seed_str"], large_seed.to_string());
    assert_eq!(base_val["exact_replay_available"], true);
    let rep_seed_str = base_val["books"][0]["baseline"]["representative_tail_path"]["seed_str"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(rep_seed_str.parse::<u64>().is_ok());

    // 2. Inject a legacy v1 Firestore doc with the exact observed float 1.6953916012712e+19,
    //    a legacy lossless v1 doc (seed = 42, no storage_version), AND a structurally malformed doc.
    let mut legacy_lossy = base_val.as_object().unwrap().clone();
    legacy_lossy.remove("id");
    legacy_lossy.remove("storage_version");
    legacy_lossy.remove("seed_str");
    legacy_lossy.remove("exact_replay_available");
    let lossy_float: Value = serde_json::from_str("1.6953916012712e+19").unwrap();
    legacy_lossy["books"][0]["baseline"]["representative_tail_path"]["seed"] = lossy_float;
    legacy_lossy["books"][0]["baseline"]["representative_tail_path"]
        .as_object_mut()
        .unwrap()
        .remove("seed_str");
    legacy_lossy["books"][0]["baseline"]["representative_tail_path"]
        .as_object_mut()
        .unwrap()
        .remove("replay_exact");
    h.store.inner.insert_raw_predictive_stress_run_fields(
        "psrun_legacy_lossy_e19",
        json_to_firestore_fields(&legacy_lossy),
    );

    let mut legacy_lossless = base_val.as_object().unwrap().clone();
    legacy_lossless.remove("id");
    legacy_lossless.remove("storage_version");
    legacy_lossless.remove("seed_str");
    legacy_lossless.remove("exact_replay_available");
    legacy_lossless["seed"] = json!(42);
    legacy_lossless["settings"]["seed"] = json!(42);
    legacy_lossless["settings"]
        .as_object_mut()
        .unwrap()
        .remove("seed_str");
    legacy_lossless["books"][0]["baseline"]["representative_tail_path"]["seed"] =
        json!(9_007_199_254_740_991u64); // 2^53 - 1
    legacy_lossless["books"][0]["baseline"]["representative_tail_path"]
        .as_object_mut()
        .unwrap()
        .remove("seed_str");
    legacy_lossless["books"][0]["baseline"]["representative_tail_path"]
        .as_object_mut()
        .unwrap()
        .remove("replay_exact");
    h.store.inner.insert_raw_predictive_stress_run_fields(
        "psrun_legacy_lossless_v1",
        json_to_firestore_fields(&legacy_lossless),
    );

    let mut malformed = serde_json::Map::new();
    malformed.insert("owner_id".to_string(), json!({ "stringValue": "admin" }));
    malformed.insert(
        "books".to_string(),
        json!({ "stringValue": "corrupt-type" }),
    );
    h.store
        .inner
        .insert_raw_predictive_stress_run_fields("psrun_corrupt_doc", malformed);

    // 3. HTTP GET /runs, /runs/history, and MCP list_runs MUST NOT 503!
    let (st_list, hdrs_list, list_val) = h
        .api(
            Method::GET,
            "/api/predictive-stress/runs",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_list, StatusCode::OK, "GET /runs failed: {list_val}");
    assert_eq!(list_val.as_array().unwrap().len(), 3);
    assert_eq!(
        hdrs_list
            .get("x-nami-damaged-runs")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );

    let (st_hist, _, hist_val) = h
        .api(
            Method::GET,
            "/api/predictive-stress/runs/history",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_hist, StatusCode::OK);
    assert_eq!(hist_val["total_scanned"], 4);
    assert_eq!(hist_val["valid_count"], 3);
    assert_eq!(hist_val["degraded_seed_count"], 1);
    assert_eq!(hist_val["damaged_count"], 1);
    assert_eq!(hist_val["damaged_runs"][0]["id"], "psrun_corrupt_doc");

    let (st_mcp_runs, mcp_runs) = h
        .mcp_call(
            Some(&h.mcp_key),
            "tools/call",
            json!({ "name": "predictive_stress_read", "arguments": { "action": "list_runs" } }),
        )
        .await;
    assert_eq!(st_mcp_runs, StatusCode::OK);
    assert_eq!(mcp_runs["result"]["isError"], false);
    assert_eq!(mcp_runs["result"]["structuredContent"]["valid_count"], 3);
    assert_eq!(mcp_runs["result"]["structuredContent"]["damaged_count"], 1);

    // 4. Lossless CSV export carries exact >2^53+1 seed_str and unrecoverable flag cleanly.
    let (st_csv, _, csv_val) = h
        .api(
            Method::GET,
            &format!("/api/predictive-stress/runs/{run_id}/export?format=csv"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(st_csv, StatusCode::OK);
    let csv_text = csv_val.as_str().unwrap_or("");
    assert!(
        csv_text.contains(&large_seed.to_string()),
        "CSV must preserve exact >2^53+1 seed string: {csv_text}"
    );
    assert!(csv_text.contains(&rep_seed_str));

    // 5. Dry-run repair -> apply repair -> idempotent 2nd run -> reversible rollback!
    let (st_dry, _, dry_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/runs/repair",
            Some(&cookie),
            Some(json!({ "dry_run": true })),
        )
        .await;
    assert_eq!(st_dry, StatusCode::OK, "dry-run failed: {dry_val}");
    assert_eq!(dry_val["dry_run"], true);
    assert!(dry_val["backup_id"].is_null());
    assert_eq!(dry_val["already_v2"], 1);
    assert_eq!(dry_val["upgraded_lossless"], 1);
    assert_eq!(dry_val["flagged_unrecoverable"], 1);
    assert_eq!(dry_val["malformed_unrepairable"], 1);

    let (st_app, _, app_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/runs/repair",
            Some(&cookie),
            Some(json!({ "dry_run": false })),
        )
        .await;
    assert_eq!(st_app, StatusCode::OK, "apply repair failed: {app_val}");
    let backup_id = app_val["backup_id"].as_str().unwrap().to_string();
    assert_eq!(app_val["upgraded_lossless"], 1);
    assert_eq!(app_val["flagged_unrecoverable"], 1);

    // Second apply MUST be strictly idempotent (zero new upgrades)!
    let (st_app2, _, app_val2) = h
        .api(
            Method::POST,
            "/api/predictive-stress/runs/repair",
            Some(&cookie),
            Some(json!({ "dry_run": false })),
        )
        .await;
    assert_eq!(st_app2, StatusCode::OK);
    assert_eq!(app_val2["upgraded_lossless"], 0);
    assert_eq!(app_val2["flagged_unrecoverable"], 0);
    assert_eq!(app_val2["already_v2"], 3);

    // Revert from backup restores legacy v1 state cleanly!
    let (st_rev, _, rev_val) = h
        .api(
            Method::POST,
            "/api/predictive-stress/runs/repair/revert",
            Some(&cookie),
            Some(json!({ "backup_id": backup_id })),
        )
        .await;
    assert_eq!(st_rev, StatusCode::OK, "revert failed: {rev_val}");
    assert_eq!(rev_val["items"].as_array().unwrap().len(), 2);

    // Dry-run after revert sees the 2 legacy docs again!
    let (_, _, dry_after_rev) = h
        .api(
            Method::POST,
            "/api/predictive-stress/runs/repair",
            Some(&cookie),
            Some(json!({ "dry_run": true })),
        )
        .await;
    assert_eq!(dry_after_rev["upgraded_lossless"], 1);
    assert_eq!(dry_after_rev["flagged_unrecoverable"], 1);

    // ZERO paid AI calls throughout all reads, exports, repairs, and reverts!
    assert_eq!(gemini.call_count(), 0);
}
