use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use indexmap::IndexMap;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::schemas::{
    DisplayFxRatesResponse, InterestSignalRequest, InterestSignalResponse, MetricsCostDay,
    MetricsResponse, ReadinessResponse, StatusResponse, SupportedLanguage, UsageSummary,
};
use nami_core::{NAMI_ENGINE_VERSION, PROMPT_VERSION};
use nami_llm::today_key;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::context::RequestContext;
use crate::errors::{ApiError, AppJson, AppQuery};
use crate::metrics::{aggregate, LOG_RETENTION_DAYS};
use crate::routes::extract_context;
use crate::state::AppState;

const PUBLIC_CACHE_300: &str = "public, max-age=300";
const NO_STORE: &str = "no-store";
const MAX_INTEREST_BODY_BYTES: usize = 1024;
const READY_TIMEOUT_SECS: u64 = 5;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/ready", get(ready))
        .route("/api/status", get(status))
        .route("/api/usage", get(usage))
        .route("/api/metrics", get(metrics))
        .route(
            "/api/interest",
            post(record_interest).layer(DefaultBodyLimit::max(MAX_INTEREST_BODY_BYTES)),
        )
        .route("/api/docs/methodology", get(methodology))
        .route("/api/fx/rates", get(display_fx_rates))
        .route("/api/meta", get(meta))
}

/// `GET /api/health` — fast, dependency-free liveness probe.
pub async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// `GET /api/ready` — bounded parallel readiness probe across Firestore, GCS, and Gemini.
pub async fn ready(State(state): State<AppState>) -> (StatusCode, Json<ReadinessResponse>) {
    let timeout = Duration::from_secs(READY_TIMEOUT_SECS);
    let (fs_res, gcs_res, gemini_res) = tokio::join!(
        tokio::time::timeout(timeout, state.store.ping()),
        tokio::time::timeout(timeout, (state.gcs_bucket_ping)()),
        tokio::time::timeout(timeout, state.gemini_transport.verify_ready()),
    );

    let status_of = |res: std::result::Result<nami_core::errors::Result<()>, _>| match res {
        Ok(Ok(())) => "ok".to_string(),
        _ => "unavailable".to_string(),
    };

    let mut checks = IndexMap::with_capacity(3);
    checks.insert("firestore".to_string(), status_of(fs_res));
    checks.insert("gcs".to_string(), status_of(gcs_res));
    checks.insert("gemini".to_string(), status_of(gemini_res));

    let all_ok = checks.values().all(|v| v == "ok");
    let status_code = if all_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status_code,
        Json(ReadinessResponse {
            ready: all_ok,
            checks,
        }),
    )
}

/// `GET /api/status` — public service status & guardrails (spend is admin-only; always 200).
pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Json<StatusResponse> {
    let ctx = extract_context(ext);
    let is_admin = state.access_mode(&headers, Some(&ctx)) == "admin";

    let (ready_flag, usage_doc) = match state.store.usage_daily(&today_key()).await {
        Ok(doc) => (true, doc),
        Err(_) => (false, Default::default()),
    };

    let mut rate_limits = IndexMap::with_capacity(2);
    rate_limits.insert("llm".to_string(), state.config.rate_limit_llm.clone());
    rate_limits.insert("unlock".to_string(), state.config.rate_limit_unlock.clone());

    let curated_factors = state.deps.warm_cache.curated_factor_status().await;

    Json(StatusResponse {
        service: "nami".to_string(),
        nami_engine_version: NAMI_ENGINE_VERSION.to_string(),
        prompt_version: PROMPT_VERSION.to_string(),
        model_id: state.config.vertex_model_id.clone(),
        environment: state.config.environment.clone(),
        ready: ready_flag,
        disclaimer: DISCLAIMER_SHORT.to_string(),
        rate_limits,
        daily_cost_cap_usd: state.config.daily_llm_cost_cap_usd,
        daily_run_cap: state.config.daily_llm_run_cap,
        runs_today: usage_doc.runs,
        est_cost_today_usd: if is_admin {
            Some(usage_doc.spent)
        } else {
            None
        },
        curated_factors,
    })
}

/// `GET /api/usage` — admin-only UTC-day LLM usage & budget summary.
pub async fn usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<UsageSummary>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading usage")?;

    let day = today_key();
    let doc = state.store.usage_daily(&day).await.unwrap_or_default();

    Ok(Json(UsageSummary {
        day,
        runs: doc.runs,
        calls: doc.calls,
        tokens_in: doc.tokens_in,
        tokens_out: doc.tokens_out,
        spent_usd: doc.spent,
        reserved_usd: doc.reserved,
        cost_cap_usd: state.config.daily_llm_cost_cap_usd,
        run_cap: state.config.daily_llm_run_cap,
    }))
}

fn default_metrics_days() -> i64 {
    7
}

#[derive(Debug, Deserialize)]
pub struct MetricsQuery {
    #[serde(default = "default_metrics_days")]
    pub days: i64,
    #[serde(default)]
    pub include_synthetic: bool,
}

fn round_4_ties_even(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let rounded = (v * 10_000.0).round_ties_even() / 10_000.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// `GET /api/metrics` — admin-only usage + cost telemetry with independent log degradation.
pub async fn metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(query): AppQuery<MetricsQuery>,
) -> Result<Json<MetricsResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading metrics")?;

    let days = query.days.clamp(1, LOG_RETENTION_DAYS as i64) as usize;
    let include_synthetic = query.include_synthetic;

    let today = Utc::now().date_naive();
    let day_keys: Vec<String> = (0..days)
        .rev()
        .map(|offset| {
            (today - chrono::Duration::days(offset as i64))
                .format("%Y-%m-%d")
                .to_string()
        })
        .collect();

    let (logs_res, usage_res) = tokio::join!(
        (state.metrics_fetcher)(days),
        state.store.usage_daily_batch(&day_keys),
    );

    let (window, logs_available, logs_error) = match logs_res {
        Ok(entries) => (aggregate(&entries, days, include_synthetic), true, None),
        Err(err) => {
            let truncated: String = err.to_string().chars().take(300).collect();
            (
                aggregate(&[], days, include_synthetic),
                false,
                Some(truncated),
            )
        }
    };

    let usage_by_day = usage_res.unwrap_or_default();
    let cost_daily: Vec<MetricsCostDay> = day_keys
        .into_iter()
        .map(|day| {
            let doc = usage_by_day.get(&day).cloned().unwrap_or_default();
            MetricsCostDay {
                day,
                runs: doc.runs,
                calls: doc.calls,
                spent_usd: round_4_ties_even(doc.spent),
                tokens_in: doc.tokens_in,
                tokens_out: doc.tokens_out,
            }
        })
        .collect();

    Ok(Json(MetricsResponse {
        days,
        entries_scanned: window.entries_scanned,
        truncated: window.truncated,
        synthetic_excluded: window.synthetic_excluded,
        include_synthetic,
        log_retention_days: LOG_RETENTION_DAYS,
        logs_available,
        logs_error,
        daily: window.daily,
        top_paths: window.top_paths,
        routes: window.routes,
        scenario_runs: window.scenario_runs,
        portfolio_runs: window.portfolio_runs,
        interest_signals: window.interest_signals,
        status_counts: window.status_counts,
        top_errors: window.top_errors,
        totals: window.totals,
        cost_daily,
        cost_cap_usd: state.config.daily_llm_cost_cap_usd,
        run_cap: state.config.daily_llm_run_cap,
    }))
}

/// `POST /api/interest` — anonymous, zero-PII, allowlisted feature-interest signal.
///
/// Stores nothing in the document store or object storage; tags the structured
/// `nami.access` log line with the static allowlisted key so `GET /api/metrics`
/// aggregates unique visitor demand in memory without persisting personal data.
pub async fn record_interest(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(payload): AppJson<InterestSignalRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    let _mode = state.access_mode(&headers, Some(&ctx));
    state.check_interest_limit(&ctx)?;
    ctx.tag_interest_feature(payload.feature.as_str());

    let mut response = Json(InterestSignalResponse { recorded: true }).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct MethodologyQuery {
    #[serde(default)]
    pub lang: SupportedLanguage,
}

fn locate_default_docs_dir() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("docs"),
        PathBuf::from("../docs"),
        PathBuf::from("../../docs"),
        PathBuf::from("../../../docs"),
        PathBuf::from("/app/docs"),
    ];
    for candidate in candidates {
        if candidate.join("methodology.md").is_file() {
            return Some(candidate);
        }
    }
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let mut cur = PathBuf::from(manifest_dir);
        for _ in 0..5 {
            let candidate = cur.join("docs");
            if candidate.join("methodology.md").is_file() {
                return Some(candidate);
            }
            if !cur.pop() {
                break;
            }
        }
    }
    None
}

fn read_methodology_from_dir(dir: &Path, lang: SupportedLanguage) -> Option<String> {
    let en_path = dir.join("methodology.md");
    if !en_path.is_file() {
        return None;
    }
    if lang == SupportedLanguage::Ja {
        let ja_path = dir.join("methodology.ja.md");
        if ja_path.is_file() {
            if let Ok(text) = std::fs::read_to_string(&ja_path) {
                return Some(text);
            }
        }
    }
    std::fs::read_to_string(&en_path).ok()
}

fn cached_default_methodology(lang: SupportedLanguage) -> Option<&'static str> {
    static EN_CACHE: OnceLock<Option<String>> = OnceLock::new();
    static JA_CACHE: OnceLock<Option<String>> = OnceLock::new();

    let cell = match lang {
        SupportedLanguage::En => &EN_CACHE,
        SupportedLanguage::Ja => &JA_CACHE,
    };
    cell.get_or_init(|| {
        let dir = locate_default_docs_dir()?;
        read_methodology_from_dir(&dir, lang)
    })
    .as_deref()
}

/// `GET /api/docs/methodology?lang=en|ja` — cached markdown methodology text.
pub async fn methodology(
    State(state): State<AppState>,
    AppQuery(query): AppQuery<MethodologyQuery>,
) -> Result<Response, ApiError> {
    let body = match &state.docs_dir {
        Some(custom_dir) => read_methodology_from_dir(custom_dir, query.lang),
        None => cached_default_methodology(query.lang).map(str::to_string),
    };

    let Some(text) = body else {
        return Err(ApiError::not_found("Methodology document not found."));
    };

    let mut response = text.into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    Ok(response)
}

/// `GET /api/fx/rates` — free T-1 display FX rates (fail-closed empty map on outage).
pub async fn display_fx_rates(State(state): State<AppState>) -> Response {
    let payload: DisplayFxRatesResponse = state
        .deps
        .warm_cache
        .get_display_fx_rates(None, state.deps.market.as_ref())
        .await;
    let mut response = Json(payload).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    response
}

/// `GET /api/meta` — public educational disclaimer.
pub async fn meta() -> Response {
    let mut response = Json(json!({ "disclaimer": DISCLAIMER_SHORT })).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    response
}
