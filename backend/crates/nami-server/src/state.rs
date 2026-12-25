use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use http::{HeaderMap, Uri};
use nami_core::analysis::AnalysisReviewRecord;
use nami_core::config::Config;
use nami_core::errors::Result;
use nami_core::predictive_stress::PredictiveJobStatusRecord;
use nami_core::schemas::AuditEntry;
use nami_core::traits::{AccessTokenProvider, GeminiTransport, PersistenceStore};
use nami_data::GcsJsonCache;
use nami_llm::{
    enforce_run_cap, today_key, AnalysisReviewCache, GeminiService, MeteredGeminiTransport,
    PredictiveRefreshSingleFlight, RunTelemetry, ScenarioEngineDeps,
};

use crate::context::RequestContext;
use crate::errors::{map_run_error, ApiError};
use crate::metrics::{fetch_access_entries, LogEntry, MAX_LOG_ENTRIES};
use crate::ratelimit::InMemoryRateLimiter;
use crate::security;
use crate::spa::SpaConfig;

pub type GcsPingFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
pub type GcsPingFn = Arc<dyn Fn() -> GcsPingFuture + Send + Sync>;

pub type MetricsFetchFuture = Pin<Box<dyn Future<Output = Result<Vec<LogEntry>>> + Send>>;
pub type MetricsFetcherFn = Arc<dyn Fn(usize) -> MetricsFetchFuture + Send + Sync>;

/// Shared application state injected into every Axum route handler.
/// Cheaply cloneable via `Arc`-backed handles.
#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub deps: Arc<ScenarioEngineDeps>,
    pub store: Arc<dyn PersistenceStore>,
    pub gemini_transport: Arc<dyn GeminiTransport>,
    pub auth_provider: Option<Arc<dyn AccessTokenProvider>>,
    pub gcs_bucket_ping: GcsPingFn,
    pub http_client: reqwest::Client,
    pub llm_limiter: Arc<InMemoryRateLimiter>,
    pub unlock_limiter: Arc<InMemoryRateLimiter>,
    pub interest_limiter: Arc<InMemoryRateLimiter>,
    /// `None` in production (reads `PASSCODE` env dynamically); `Some(...)` in tests
    /// (`Some("")` simulates an unconfigured passcode without mutating process env).
    pub passcode_override: Option<String>,
    pub spa_config: SpaConfig,
    pub docs_dir: Option<PathBuf>,
    pub metrics_fetcher: MetricsFetcherFn,
    pub predictive_refresh_sf: Arc<PredictiveRefreshSingleFlight>,
    pub predictive_jobs: Arc<Mutex<HashMap<String, PredictiveJobStatusRecord>>>,
    pub analysis_review_cache: Arc<AnalysisReviewCache>,
    pub analysis_run_reviews: Arc<Mutex<HashMap<String, Vec<AnalysisReviewRecord>>>>,
}

const MAX_CACHED_RUN_REVIEW_KEYS: usize = 128;
const MAX_REVIEWS_PER_RUN: usize = 16;
/// Process-wide cap on concurrent heavy Monte Carlo simulations (`10k-100k` paths /
/// `600`-month wealth trajectories) to keep peak heap safely within 512 MiB / 1 vCPU Cloud Run.
const MAX_CONCURRENT_MC_SIMULATIONS: usize = 2;

pub fn mc_simulation_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_MC_SIMULATIONS)))
}

impl AppState {
    pub fn remember_run_review(&self, run_id: &str, review: AnalysisReviewRecord) {
        let mut guard = self
            .analysis_run_reviews
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_CACHED_RUN_REVIEW_KEYS && !guard.contains_key(run_id) {
            // Evict the oldest-updated run entry so in-memory reviews stay strictly bounded.
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, recs)| recs.last().map(|r| r.created_at))
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        let entry = guard.entry(run_id.to_string()).or_default();
        if !entry.iter().any(|r| r.review_id == review.review_id) {
            if entry.len() >= MAX_REVIEWS_PER_RUN {
                entry.remove(0);
            }
            entry.push(review);
        }
    }

    pub fn get_run_reviews(&self, run_id: &str) -> Vec<AnalysisReviewRecord> {
        self.analysis_run_reviews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Resolve the active admin passcode (either from `passcode_override` or `PASSCODE` env).
    pub fn passcode(&self) -> Option<String> {
        match &self.passcode_override {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            None => security::configured_passcode(),
        }
    }

    /// Resolve `"admin"` or `"visitor"` for the request and tag `RequestContext` when present.
    pub fn access_mode(&self, headers: &HeaderMap, ctx: Option<&RequestContext>) -> &'static str {
        let prev = if self.passcode_override.is_some() {
            None
        } else {
            self.config.passcode_previous.as_deref()
        };
        security::access_mode_for_request_with_fallback(
            headers,
            ctx,
            self.passcode_override.as_deref(),
            prev,
        )
    }

    /// Enforce admin access or return `403 "{action} requires admin mode."`.
    pub fn require_admin(
        &self,
        headers: &HeaderMap,
        ctx: Option<&RequestContext>,
        action: &str,
    ) -> std::result::Result<(), ApiError> {
        let mode = self.access_mode(headers, ctx);
        if !security::can_use_free_text_scenario(mode) {
            return Err(ApiError::forbidden(format!(
                "{action} requires admin mode."
            )));
        }
        Ok(())
    }

    /// Enforce per-IP sliding-window LLM/market-data rate limit.
    pub fn check_llm_limit(&self, ctx: &RequestContext) -> std::result::Result<(), ApiError> {
        self.llm_limiter
            .check(&ctx.client_ip)
            .map_err(|err| ApiError::rate_limited(err.to_string()))
    }

    /// Enforce per-IP sliding-window auth unlock rate limit.
    pub fn check_unlock_limit(&self, ctx: &RequestContext) -> std::result::Result<(), ApiError> {
        self.unlock_limiter
            .check(&ctx.client_ip)
            .map_err(|err| ApiError::rate_limited(err.to_string()))
    }

    /// Same rate as unlock, counted separately so failed MCP tokens never block sign-in.
    pub fn check_mcp_auth_limit(&self, ctx: &RequestContext) -> std::result::Result<(), ApiError> {
        self.unlock_limiter
            .check(&format!("mcp:{}", ctx.client_ip))
            .map_err(|err| ApiError::rate_limited(err.to_string()))
    }

    /// Enforce per-IP sliding-window limit on anonymous feature-interest signals.
    pub fn check_interest_limit(&self, ctx: &RequestContext) -> std::result::Result<(), ApiError> {
        self.interest_limiter
            .check(&ctx.client_ip)
            .map_err(|err| ApiError::rate_limited(err.to_string()))
    }

    /// Check the read-only daily paid-run cap and wrap `gemini_transport` in a
    /// request-scoped [`MeteredGeminiTransport`] + [`GeminiService`].
    pub async fn metered_gemini(
        &self,
    ) -> std::result::Result<(GeminiService, Arc<RunTelemetry>), ApiError> {
        let day = today_key();
        enforce_run_cap(self.store.as_ref(), &self.config, &day)
            .await
            .map_err(map_run_error)?;
        let telemetry = Arc::new(RunTelemetry::new());
        let metered = Arc::new(MeteredGeminiTransport::new(
            Arc::clone(&self.gemini_transport),
            Arc::clone(&self.store),
            self.config.clone(),
            Arc::clone(&telemetry),
            Some(day),
        ));
        Ok((GeminiService::new(metered, &self.config), telemetry))
    }

    /// Best-effort append to the Firestore audit trail (never fails the caller).
    pub fn audit(
        &self,
        action: &str,
        target_type: &str,
        target_id: Option<String>,
        ctx: Option<&RequestContext>,
    ) -> impl Future<Output = ()> + Send + 'static {
        let store = Arc::clone(&self.store);
        let entry = AuditEntry {
            action: action.to_string(),
            target_type: target_type.to_string(),
            target_id,
            request_id: ctx.map(|c| c.request_id.clone()),
            ip_hash: ctx.map(|c| c.ip_hash.clone()),
            at: Utc::now(),
        };
        async move {
            if let Err(err) = store.write_audit(&entry).await {
                tracing::warn!(action = %entry.action, "Audit write failed (continuing): {err}");
            }
        }
    }

    /// Detect HTTPS (direct or via rightmost `X-Forwarded-Proto`) and `prod` environment for cookie flags.
    pub fn cookie_flags(&self, headers: &HeaderMap, uri: &Uri) -> (bool, bool) {
        let forwarded_https = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|raw| {
                raw.rsplit(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("https")
            });
        let is_https = uri.scheme_str() == Some("https") || forwarded_https;
        let is_prod = self.config.environment.eq_ignore_ascii_case("prod");
        (is_https, is_prod)
    }

    /// Record or update an in-memory Predictive Stress job status entry (bounded to 256 records).
    pub fn record_predictive_job(&self, record: PredictiveJobStatusRecord) {
        let mut guard = self
            .predictive_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() >= 256 && !guard.contains_key(&record.job_id) {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.updated_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(record.job_id.clone(), record);
    }

    /// Owner-scoped lookup of a Predictive Stress job status record.
    pub fn get_predictive_job(
        &self,
        job_id: &str,
        owner_id: &str,
    ) -> Option<PredictiveJobStatusRecord> {
        let guard = self
            .predictive_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .get(job_id)
            .filter(|rec| rec.owner_id == owner_id)
            .cloned()
    }
}

/// Production GCS bucket readiness ping wrapping [`GcsJsonCache::ping`].
pub fn default_gcs_ping(cache: Arc<GcsJsonCache>) -> GcsPingFn {
    Arc::new(move || {
        let cache = Arc::clone(&cache);
        Box::pin(async move { cache.ping().await })
    })
}

/// Production Cloud Logging access-entry fetcher for `GET /api/metrics`.
pub fn default_cloud_logging_fetcher(
    http_client: reqwest::Client,
    auth: Arc<dyn AccessTokenProvider>,
    project_id: String,
) -> MetricsFetcherFn {
    Arc::new(move |days| {
        let http = http_client.clone();
        let auth = Arc::clone(&auth);
        let project = project_id.clone();
        Box::pin(async move {
            fetch_access_entries(&http, auth.as_ref(), &project, days, MAX_LOG_ENTRIES).await
        })
    })
}
