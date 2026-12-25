//! Paid-Gemini metering and daily budget / run-cap breaker.
//!
//! Budget enforcement lives at the single [`GeminiTransport`] chokepoint so every
//! paid call — including retries and narrative-Shapley subset fan-out — reserves
//! an estimate before the model call and reconciles against actual billable tokens
//! immediately after, while cache hits (zero calls) cost nothing.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;

use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::traits::{
    utc_day_key, GeminiTransport, GenerateContentRequest, GenerateContentResponse, PersistenceStore,
};

/// Nominal per-call input-token reservation used to estimate pre-call spend.
pub const RESERVE_TOKENS_IN: u64 = 8_000;

/// Nominal per-call output-token reservation (sized to cover thinking tokens).
pub const RESERVE_TOKENS_OUT: u64 = 4_000;

/// Current UTC calendar day key (`YYYY-MM-DD`).
pub fn today_key() -> String {
    utc_day_key(Utc::now())
}

/// Estimated USD cost for `(tokens_in, tokens_out)` under the configured list prices.
///
/// `tokens_out` must already include thinking tokens (billed at the output rate).
pub fn cost_usd(tokens_in: u64, tokens_out: u64, config: &Config) -> f64 {
    (tokens_in as f64) / 1_000_000.0 * config.price_input_per_mtok
        + (tokens_out as f64) / 1_000_000.0 * config.price_output_per_mtok
}

/// Snapshot of request-scoped paid Gemini usage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunTelemetrySnapshot {
    pub calls: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub est_cost_usd: f64,
}

/// Thread-safe request-scoped accumulator for paid Gemini usage.
#[derive(Debug, Default)]
pub struct RunTelemetry {
    inner: Mutex<RunTelemetrySnapshot>,
}

impl RunTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, tokens_in: u64, tokens_out: u64, cost: f64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.calls += 1;
        guard.tokens_in += tokens_in;
        guard.tokens_out += tokens_out;
        guard.est_cost_usd += cost;
    }

    pub fn snapshot(&self) -> RunTelemetrySnapshot {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn calls(&self) -> u64 {
        self.snapshot().calls
    }

    pub fn tokens_in(&self) -> u64 {
        self.snapshot().tokens_in
    }

    pub fn tokens_out(&self) -> u64 {
        self.snapshot().tokens_out
    }

    pub fn est_cost_usd(&self) -> f64 {
        self.snapshot().est_cost_usd
    }
}

/// Read-only daily paid-run cap check.
///
/// Cache hits never make a paid model call, so this gate does NOT increment the
/// counter — [`MeteredGeminiTransport`] books the run on the request's first paid
/// call. Store outages fail CLOSED so unknown quota never permits unbudgeted spend.
pub async fn enforce_run_cap(
    store: &dyn PersistenceStore,
    config: &Config,
    day: &str,
) -> Result<()> {
    let runs = match store.usage_daily(day).await {
        Ok(doc) => doc.runs,
        Err(err) => {
            tracing::warn!("usage_daily failed during run-cap check (failing closed): {err}");
            return Err(NamiError::StoreUnavailable(format!(
                "Budget store unavailable; refusing unbudgeted Gemini call: {err}"
            )));
        }
    };
    if runs >= config.daily_llm_run_cap {
        return Err(NamiError::RunCapExceeded(
            "Daily scenario run cap reached; try again tomorrow.".to_string(),
        ));
    }
    Ok(())
}

/// [`GeminiTransport`] wrapper implementing reserve -> call -> reconcile budget
/// metering and request-scoped [`RunTelemetry`].
pub struct MeteredGeminiTransport {
    inner: Arc<dyn GeminiTransport>,
    store: Arc<dyn PersistenceStore>,
    config: Config,
    telemetry: Arc<RunTelemetry>,
    day: String,
    cap: f64,
    estimate: f64,
    run_counted: Mutex<bool>,
}

impl MeteredGeminiTransport {
    pub fn new(
        inner: Arc<dyn GeminiTransport>,
        store: Arc<dyn PersistenceStore>,
        config: Config,
        telemetry: Arc<RunTelemetry>,
        day: Option<String>,
    ) -> Self {
        let cap = config.daily_llm_cost_cap_usd;
        let estimate = cost_usd(RESERVE_TOKENS_IN, RESERVE_TOKENS_OUT, &config);
        Self {
            inner,
            store,
            config,
            telemetry,
            day: day.unwrap_or_else(today_key),
            cap,
            estimate,
            run_counted: Mutex::new(false),
        }
    }

    pub fn telemetry(&self) -> &Arc<RunTelemetry> {
        &self.telemetry
    }

    pub fn day(&self) -> &str {
        &self.day
    }

    pub fn estimate(&self) -> f64 {
        self.estimate
    }

    fn claim_run_count(&self) -> bool {
        let mut counted = self.run_counted.lock().unwrap_or_else(|e| e.into_inner());
        if !*counted {
            *counted = true;
            true
        } else {
            false
        }
    }

    /// Runs on its own task, so a caller that disconnects now cannot lose the booking.
    async fn settle(&self, reserved: f64, actual: f64, tokens_in: u64, tokens_out: u64) {
        let store = Arc::clone(&self.store);
        let day = self.day.clone();
        let booking = tokio::spawn(async move {
            if let Err(err) = store
                .settle_budget(&day, reserved, actual, tokens_in, tokens_out)
                .await
            {
                tracing::error!(
                    day = %day,
                    reserved,
                    actual,
                    error = %err,
                    "Failed to book LLM spend"
                );
            }
        });
        let _ = booking.await;
    }

    fn release_run_count(&self) {
        let mut counted = self.run_counted.lock().unwrap_or_else(|e| e.into_inner());
        *counted = false;
    }
}

/// Drop guard that reconciles a persistent budget reservation if the owning
/// `generate_content` future is cancelled mid-flight (e.g., client TCP disconnect).
struct BudgetReservationGuard {
    store: Arc<dyn PersistenceStore>,
    day: String,
    reserved_amt: f64,
    armed: bool,
}

impl BudgetReservationGuard {
    fn new(store: Arc<dyn PersistenceStore>, day: String, reserved_amt: f64) -> Self {
        Self {
            store,
            day,
            reserved_amt,
            armed: reserved_amt > 0.0,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BudgetReservationGuard {
    fn drop(&mut self) {
        if !self.armed || self.reserved_amt <= 0.0 {
            return;
        }
        let store = Arc::clone(&self.store);
        let day = std::mem::take(&mut self.day);
        let reserved = self.reserved_amt;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                // Release reserved headroom on cancelled call (book conservative 0 actual
                // so a cancelled disconnect cannot permanently exhaust daily reserved cap).
                if let Err(err) = store.settle_budget(&day, reserved, 0.0, 0, 0).await {
                    tracing::warn!(
                        day = %day,
                        reserved,
                        error = %err,
                        "Failed to release reserved LLM budget after request cancellation"
                    );
                }
            });
        }
    }
}

#[async_trait]
impl GeminiTransport for MeteredGeminiTransport {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        // Atomically claim the single run-count bit so concurrent fan-out tasks
        // (e.g. narrative-Shapley subsets) never double-book `runs`.
        let should_count_run = self.claim_run_count();

        let did_reserve = match self
            .store
            .reserve_budget(&self.day, self.estimate, self.cap, should_count_run)
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                if should_count_run {
                    self.release_run_count();
                }
                return Err(NamiError::BudgetExceeded(
                    "Daily LLM budget cap reached; try again tomorrow.".to_string(),
                ));
            }
            Err(err @ NamiError::BudgetExceeded(_)) => {
                if should_count_run {
                    self.release_run_count();
                }
                return Err(err);
            }
            Err(err) => {
                // Fail closed on store/contention errors so unknown budget never spends blindly.
                if should_count_run {
                    self.release_run_count();
                }
                tracing::warn!("reserve_budget failed (failing closed): {err}");
                return Err(NamiError::StoreUnavailable(format!(
                    "Budget store unavailable; refusing unbudgeted Gemini call: {err}"
                )));
            }
        };

        let reserved_amt = if did_reserve { self.estimate } else { 0.0 };
        let mut cancel_guard =
            BudgetReservationGuard::new(Arc::clone(&self.store), self.day.clone(), reserved_amt);

        let response = match self.inner.generate_content(req).await {
            Ok(resp) => resp,
            Err(err) => {
                cancel_guard.disarm();
                // Conservative reconcile: book the estimate so failed calls still count.
                self.settle(reserved_amt, self.estimate, 0, 0).await;
                self.telemetry.record(0, 0, self.estimate);
                return Err(err);
            }
        };

        cancel_guard.disarm();
        let tokens_in = response.usage.tokens_in;
        let tokens_out = response.usage.tokens_out;
        // A reply without token counts was still billed, so book the estimate for it.
        let actual = if tokens_in == 0 && tokens_out == 0 {
            self.estimate
        } else {
            cost_usd(tokens_in, tokens_out, &self.config)
        };
        self.settle(reserved_amt, actual, tokens_in, tokens_out)
            .await;
        self.telemetry.record(tokens_in, tokens_out, actual);
        Ok(response)
    }

    async fn generate_content_single_attempt(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        let should_count_run = self.claim_run_count();
        let did_reserve = match self
            .store
            .reserve_budget(&self.day, self.estimate, self.cap, should_count_run)
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                if should_count_run {
                    self.release_run_count();
                }
                return Err(NamiError::BudgetExceeded(
                    "Daily LLM budget cap reached; try again tomorrow.".to_string(),
                ));
            }
            Err(err @ NamiError::BudgetExceeded(_)) => {
                if should_count_run {
                    self.release_run_count();
                }
                return Err(err);
            }
            Err(err) => {
                // Fail closed on single-attempt metered calls so unknown budget cannot spend blindly.
                if should_count_run {
                    self.release_run_count();
                }
                return Err(NamiError::StoreUnavailable(format!(
                    "Budget store unavailable; refusing unbudgeted Gemini call: {err}"
                )));
            }
        };

        let reserved_amt = if did_reserve { self.estimate } else { 0.0 };
        let mut cancel_guard =
            BudgetReservationGuard::new(Arc::clone(&self.store), self.day.clone(), reserved_amt);

        let response = match self.inner.generate_content_single_attempt(req).await {
            Ok(resp) => resp,
            Err(err) => {
                cancel_guard.disarm();
                self.settle(reserved_amt, self.estimate, 0, 0).await;
                self.telemetry.record(0, 0, self.estimate);
                return Err(err);
            }
        };

        cancel_guard.disarm();
        let tokens_in = response.usage.tokens_in;
        let tokens_out = response.usage.tokens_out;
        // A reply without token counts was still billed, so book the estimate for it.
        let actual = if tokens_in == 0 && tokens_out == 0 {
            self.estimate
        } else {
            cost_usd(tokens_in, tokens_out, &self.config)
        };
        self.settle(reserved_amt, actual, tokens_in, tokens_out)
            .await;
        self.telemetry.record(tokens_in, tokens_out, actual);
        Ok(response)
    }

    async fn verify_ready(&self) -> Result<()> {
        self.inner.verify_ready().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use serde_json::Value;

    use nami_core::schemas::{
        AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
        PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
        SharedSnapshotRecord,
    };
    use nami_core::traits::UsageTokens;

    const DAY: &str = "2026-06-06";

    #[derive(Default)]
    struct StubStoreState {
        usage: HashMap<String, DailyUsageDoc>,
        fail_reserve: bool,
        fail_usage_daily: bool,
        settle_calls: Vec<(String, f64, f64, u64, u64)>,
        settle_delay: std::time::Duration,
        increment_run_calls: u64,
    }

    struct StubStore {
        state: Mutex<StubStoreState>,
    }

    impl StubStore {
        fn new() -> Self {
            Self {
                state: Mutex::new(StubStoreState::default()),
            }
        }
    }

    #[async_trait]
    impl PersistenceStore for StubStore {
        async fn save_scenario(&self, _record: &SavedScenarioRecord) -> Result<String> {
            unimplemented!()
        }
        async fn get_scenario(&self, _id: &str) -> Result<Option<SavedScenarioRecord>> {
            unimplemented!()
        }
        async fn list_scenarios(
            &self,
            _tag: Option<&str>,
            _limit: usize,
        ) -> Result<Vec<SavedScenarioListItem>> {
            unimplemented!()
        }
        async fn delete_scenario(&self, _id: &str) -> Result<()> {
            unimplemented!()
        }
        async fn save_shared_snapshot(&self, _record: &SharedSnapshotRecord) -> Result<String> {
            unimplemented!()
        }
        async fn get_shared_snapshot(
            &self,
            _share_id: &str,
        ) -> Result<Option<SharedSnapshotRecord>> {
            unimplemented!()
        }
        async fn create_portfolio(&self, _record: &SavedPortfolioRecord) -> Result<String> {
            unimplemented!()
        }
        async fn get_portfolio(&self, _id: &str) -> Result<Option<SavedPortfolioRecord>> {
            unimplemented!()
        }
        async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
            unimplemented!()
        }
        async fn update_portfolio(&self, _id: &str, _record: &SavedPortfolioRecord) -> Result<()> {
            unimplemented!()
        }
        async fn delete_portfolio(&self, _id: &str) -> Result<usize> {
            unimplemented!()
        }
        async fn save_snapshot(
            &self,
            _portfolio_id: &str,
            _record: &PortfolioSnapshotRecord,
        ) -> Result<String> {
            unimplemented!()
        }
        async fn get_snapshot(
            &self,
            _portfolio_id: &str,
            _snapshot_id: &str,
        ) -> Result<Option<PortfolioSnapshotRecord>> {
            unimplemented!()
        }
        async fn list_snapshots(
            &self,
            _portfolio_id: &str,
        ) -> Result<Vec<PortfolioSnapshotRecord>> {
            unimplemented!()
        }
        async fn delete_snapshot(&self, _portfolio_id: &str, _snapshot_id: &str) -> Result<()> {
            unimplemented!()
        }
        async fn save_oauth_client(&self, _record: &OAuthClientRecord) -> Result<()> {
            unimplemented!()
        }
        async fn get_oauth_client(&self, _client_id: &str) -> Result<Option<OAuthClientRecord>> {
            unimplemented!()
        }
        async fn delete_oauth_client(&self, _client_id: &str) -> Result<bool> {
            unimplemented!()
        }
        async fn save_oauth_code(&self, _record: &OAuthAuthCodeRecord) -> Result<()> {
            unimplemented!()
        }
        async fn consume_oauth_code(
            &self,
            _code_hash: &str,
        ) -> Result<Option<OAuthAuthCodeRecord>> {
            unimplemented!()
        }
        async fn reserve_budget(
            &self,
            day: &str,
            amount: f64,
            cap: f64,
            count_run: bool,
        ) -> Result<bool> {
            let mut st = self.state.lock().unwrap();
            if st.fail_reserve {
                return Err(NamiError::StoreUnavailable("firestore down".to_string()));
            }
            let entry = st.usage.entry(day.to_string()).or_default();
            if entry.spent + entry.reserved + amount > cap + 1e-12 {
                return Ok(false);
            }
            entry.reserved += amount;
            if count_run {
                entry.runs += 1;
            }
            Ok(true)
        }
        async fn settle_budget(
            &self,
            day: &str,
            reserved: f64,
            actual: f64,
            tokens_in: u64,
            tokens_out: u64,
        ) -> Result<()> {
            let delay = self.state.lock().unwrap().settle_delay;
            tokio::time::sleep(delay).await;
            let mut st = self.state.lock().unwrap();
            st.settle_calls
                .push((day.to_string(), reserved, actual, tokens_in, tokens_out));
            let entry = st.usage.entry(day.to_string()).or_default();
            entry.reserved = (entry.reserved - reserved).max(0.0);
            entry.spent += actual;
            entry.calls += 1;
            entry.tokens_in += tokens_in;
            entry.tokens_out += tokens_out;
            Ok(())
        }
        async fn increment_daily_run(&self, day: &str) -> Result<u64> {
            let mut st = self.state.lock().unwrap();
            st.increment_run_calls += 1;
            let entry = st.usage.entry(day.to_string()).or_default();
            entry.runs += 1;
            Ok(entry.runs)
        }
        async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
            let st = self.state.lock().unwrap();
            if st.fail_usage_daily {
                return Err(NamiError::StoreUnavailable("down".to_string()));
            }
            Ok(st.usage.get(day).cloned().unwrap_or_default())
        }
        async fn usage_daily_batch(
            &self,
            _days: &[String],
        ) -> Result<HashMap<String, DailyUsageDoc>> {
            unimplemented!()
        }
        async fn unlock_failure_count(&self, _key: &str, _window_seconds: u64) -> Result<u32> {
            unimplemented!()
        }
        async fn record_failed_unlock(&self, _key: &str, _window_seconds: u64) -> Result<u32> {
            unimplemented!()
        }
        async fn clear_unlock_failures(&self, _key: &str) -> Result<()> {
            unimplemented!()
        }
        async fn write_audit(&self, _entry: &AuditEntry) -> Result<()> {
            unimplemented!()
        }
        async fn list_audit(&self, _limit: usize) -> Result<Vec<AuditEntry>> {
            unimplemented!()
        }
        async fn export_all(&self) -> Result<Value> {
            unimplemented!()
        }
        async fn purge_all(&self) -> Result<PurgeResponse> {
            unimplemented!()
        }
        async fn ping(&self) -> Result<()> {
            Ok(())
        }
    }

    struct StubTransport {
        result: Mutex<std::result::Result<GenerateContentResponse, String>>,
    }

    #[async_trait]
    impl GeminiTransport for StubTransport {
        async fn generate_content(
            &self,
            _req: &GenerateContentRequest,
        ) -> Result<GenerateContentResponse> {
            self.result
                .lock()
                .unwrap()
                .clone()
                .map_err(NamiError::GeminiTransient)
        }

        async fn verify_ready(&self) -> Result<()> {
            Ok(())
        }
    }

    fn dummy_req() -> GenerateContentRequest {
        GenerateContentRequest {
            system_instruction: "s".to_string(),
            user_message: "u".to_string(),
            use_google_search: false,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: None,
        }
    }

    #[test]
    fn cost_usd_uses_config_prices() {
        let cfg = Config {
            price_input_per_mtok: 1.0,
            price_output_per_mtok: 2.0,
            ..Config::default()
        };
        assert!((cost_usd(1_000_000, 500_000, &cfg) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn telemetry_accumulates() {
        let t = RunTelemetry::new();
        t.record(10, 5, 0.1);
        t.record(20, 5, 0.2);
        let snap = t.snapshot();
        assert_eq!(snap.calls, 2);
        assert_eq!(snap.tokens_in, 30);
        assert_eq!(snap.tokens_out, 10);
        assert!((snap.est_cost_usd - 0.3).abs() < 1e-12);
    }

    #[tokio::test]
    async fn enforce_run_cap_is_read_only_enforces_limit_and_fails_closed() {
        let store = StubStore::new();
        let cfg = Config {
            daily_llm_run_cap: 2,
            ..Config::default()
        };

        // Read-only: repeated checks do not increment runs.
        for _ in 0..4 {
            enforce_run_cap(&store, &cfg, DAY).await.unwrap();
        }
        assert_eq!(store.usage_daily(DAY).await.unwrap().runs, 0);

        store.increment_daily_run(DAY).await.unwrap();
        enforce_run_cap(&store, &cfg, DAY).await.unwrap();

        store.increment_daily_run(DAY).await.unwrap();
        let err = enforce_run_cap(&store, &cfg, DAY).await.unwrap_err();
        assert!(matches!(err, NamiError::RunCapExceeded(_)));

        // Store outage fails closed so unknown quota never permits unbudgeted spend.
        store.state.lock().unwrap().fail_usage_daily = true;
        let outage_err = enforce_run_cap(&store, &cfg, DAY).await.unwrap_err();
        assert!(matches!(outage_err, NamiError::StoreUnavailable(_)));
    }

    #[tokio::test]
    async fn fanout_books_one_run_and_counts_thinking_in_tokens_out() {
        let store = Arc::new(StubStore::new());
        let inner = Arc::new(StubTransport {
            result: Mutex::new(Ok(GenerateContentResponse {
                text: Some("ok".to_string()),
                usage: UsageTokens {
                    tokens_in: 1_000,
                    tokens_out: 500, // 200 answer + 300 thinking
                    thinking: 300,
                },
                grounding_chunks: Vec::new(),
                ..Default::default()
            })),
        });
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = Arc::new(MeteredGeminiTransport::new(
            inner,
            store.clone(),
            Config::default(),
            telemetry.clone(),
            Some(DAY.to_string()),
        ));

        // Concurrent fan-out of 5 calls -> exactly 1 run booked, 5 calls metered.
        let futs: Vec<_> = (0..5)
            .map(|_| {
                let m = metered.clone();
                tokio::spawn(async move { m.generate_content(&dummy_req()).await.unwrap() })
            })
            .collect();
        for f in futs {
            f.await.unwrap();
        }

        let snap = telemetry.snapshot();
        assert_eq!(snap.calls, 5);
        assert_eq!(snap.tokens_in, 5_000);
        assert_eq!(snap.tokens_out, 2_500);

        let doc = store.usage_daily(DAY).await.unwrap();
        assert_eq!(doc.runs, 1);
        assert_eq!(doc.calls, 5);
        assert_eq!(doc.tokens_out, 2_500);
        assert!(doc.reserved.abs() < 1e-12);
        assert!(doc.spent > 0.0);
    }

    #[tokio::test]
    async fn budget_cap_blocks_without_counting_run_and_releases_claim() {
        let store = Arc::new(StubStore::new());
        store.settle_budget(DAY, 0.0, 1.0, 0, 0).await.unwrap();

        let inner = Arc::new(StubTransport {
            result: Mutex::new(Ok(GenerateContentResponse::default())),
        });
        let cfg = Config {
            daily_llm_cost_cap_usd: 0.5,
            ..Config::default()
        };
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = MeteredGeminiTransport::new(
            inner,
            store.clone(),
            cfg,
            telemetry.clone(),
            Some(DAY.to_string()),
        );

        let err = metered.generate_content(&dummy_req()).await.unwrap_err();
        assert!(matches!(err, NamiError::BudgetExceeded(_)));
        assert_eq!(store.usage_daily(DAY).await.unwrap().runs, 0);
        assert_eq!(telemetry.calls(), 0);
        assert!(!*metered.run_counted.lock().unwrap());
    }

    #[tokio::test]
    async fn inner_failure_settles_estimate_conservatively() {
        let store = Arc::new(StubStore::new());
        let inner = Arc::new(StubTransport {
            result: Mutex::new(Err("boom".to_string())),
        });
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = MeteredGeminiTransport::new(
            inner,
            store.clone(),
            Config::default(),
            telemetry.clone(),
            Some(DAY.to_string()),
        );
        let expected_est = metered.estimate();

        let err = metered.generate_content(&dummy_req()).await.unwrap_err();
        assert!(matches!(err, NamiError::GeminiTransient(_)));
        assert_eq!(telemetry.calls(), 1);
        assert_eq!(telemetry.tokens_in(), 0);
        assert_eq!(telemetry.tokens_out(), 0);
        assert!((telemetry.est_cost_usd() - expected_est).abs() < 1e-12);

        let doc = store.usage_daily(DAY).await.unwrap();
        assert_eq!(doc.runs, 1);
        assert!((doc.spent - expected_est).abs() < 1e-12);
        assert!(doc.reserved.abs() < 1e-12);
    }

    #[tokio::test]
    async fn reserve_store_outage_fails_closed_without_calling_upstream() {
        let store = Arc::new(StubStore::new());
        store.state.lock().unwrap().fail_reserve = true;

        let inner = Arc::new(StubTransport {
            result: Mutex::new(Ok(GenerateContentResponse {
                text: Some("ok".to_string()),
                usage: UsageTokens {
                    tokens_in: 100,
                    tokens_out: 50,
                    thinking: 10,
                },
                grounding_chunks: Vec::new(),
                ..Default::default()
            })),
        });
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = MeteredGeminiTransport::new(
            inner,
            store.clone(),
            Config::default(),
            telemetry.clone(),
            Some(DAY.to_string()),
        );

        let err = metered.generate_content(&dummy_req()).await.unwrap_err();
        assert!(matches!(err, NamiError::StoreUnavailable(_)));
        assert_eq!(telemetry.calls(), 0);
        assert!(!*metered.run_counted.lock().unwrap());

        let st = store.state.lock().unwrap();
        assert_eq!(st.increment_run_calls, 0);
        assert!(st.settle_calls.is_empty());
    }

    #[tokio::test]
    async fn cancelling_in_flight_generation_releases_reserved_budget() {
        struct HangingTransport;
        #[async_trait]
        impl GeminiTransport for HangingTransport {
            async fn generate_content(
                &self,
                _req: &GenerateContentRequest,
            ) -> Result<GenerateContentResponse> {
                std::future::pending::<()>().await;
                unreachable!()
            }
            async fn verify_ready(&self) -> Result<()> {
                Ok(())
            }
        }

        let store = Arc::new(StubStore::new());
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = Arc::new(MeteredGeminiTransport::new(
            Arc::new(HangingTransport),
            store.clone(),
            Config::default(),
            telemetry,
            Some(DAY.to_string()),
        ));

        let m2 = metered.clone();
        let handle = tokio::spawn(async move {
            let _ = m2.generate_content(&dummy_req()).await;
        });
        // Give the spawned task a moment to reserve budget and suspend in HangingTransport.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert!(
            store.usage_daily(DAY).await.unwrap().reserved > 0.0,
            "budget should be reserved while call is in flight"
        );

        handle.abort();
        let _ = handle.await;
        // Drop guard spawns async settlement to release the reservation.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let doc = store.usage_daily(DAY).await.unwrap();
        assert!(
            doc.reserved.abs() < 1e-12,
            "cancelled call must release reserved budget, got {}",
            doc.reserved
        );
    }

    #[tokio::test]
    async fn spend_is_booked_when_the_caller_leaves_during_settlement_or_no_tokens_are_reported() {
        let metered = |store: &Arc<StubStore>, usage: UsageTokens| {
            MeteredGeminiTransport::new(
                Arc::new(StubTransport {
                    result: Mutex::new(Ok(GenerateContentResponse {
                        text: Some("ok".to_string()),
                        usage,
                        ..Default::default()
                    })),
                }),
                store.clone(),
                Config::default(),
                Arc::new(RunTelemetry::new()),
                Some(DAY.to_string()),
            )
        };
        let used = UsageTokens {
            tokens_in: 10_000,
            tokens_out: 5_000,
            thinking: 0,
        };
        let expected = cost_usd(10_000, 5_000, &Config::default());

        let store = Arc::new(StubStore::new());
        store.state.lock().unwrap().settle_delay = std::time::Duration::from_millis(40);
        let call = metered(&store, used);
        let req = dummy_req();
        let left_early = tokio::time::timeout(
            std::time::Duration::from_millis(10),
            call.generate_content(&req),
        )
        .await;
        assert!(left_early.is_err());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let day = store.usage_daily(DAY).await.unwrap();
        assert!(day.reserved.abs() < 1e-12, "{day:?}");
        assert!((day.spent - expected).abs() < 1e-12, "{day:?}");

        let store = Arc::new(StubStore::new());
        let call = metered(&store, UsageTokens::default());
        call.generate_content(&req).await.unwrap();
        let day = store.usage_daily(DAY).await.unwrap();
        assert!((day.spent - call.estimate()).abs() < 1e-12, "{day:?}");
    }
}
