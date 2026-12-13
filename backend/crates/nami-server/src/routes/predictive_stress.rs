//! Strictly admin-only, feature-flagged HTTP routes for Predictive Stress Testing.
//!
//! Security & separation invariants:
//! - Defense-in-depth `require_admin_predictive_middleware` rejects non-admin visitors
//!   with `403 Forbidden` BEFORE JSON body deserialization or feature-flag inspection.
//! - Feature flag `PREDICTIVE_STRESS_ENABLED` is `false` by default (`404 feature_disabled`).
//! - All reads, history lookups, exports, job statuses, baseline runs, and saved replays
//!   NEVER trigger paid Gemini inference. Only explicit `POST /api/predictive-stress/scenario-sets/refresh`
//!   (when `use_fallback_no_ai != true`) can dispatch a paid call.

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

use nami_core::predictive_stress::{
    PredictiveCostEstimate, PredictiveJobStatusRecord, PredictiveRunHistoryReport,
    PredictiveRunRepairReport, PredictiveScenarioSetRecord, PredictiveStressRunRecord,
};

use crate::context::RequestContext;
use crate::errors::{ApiError, AppJson, AppQuery};
use crate::predictive_stress_service::{
    self, EstimateRefreshInput, ForecastsOverviewResponse, RecordForecastOutcomeInput,
    RefreshScenariosInput, ReplayScenarioSetInput, RunBaselineInput, DEFAULT_ADMIN_OWNER_ID,
};
use crate::routes::extract_context;
use crate::state::AppState;

const NO_STORE: &str = "no-store";

async fn require_admin_predictive_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let ctx = req.extensions().get::<RequestContext>().cloned();
    if let Err(err) = state.require_admin(req.headers(), ctx.as_ref(), "Predictive Stress Testing")
    {
        return err.into_response();
    }
    if let Err(err) = predictive_stress_service::require_feature_enabled(&state) {
        return err.into_response();
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    resp
}

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/predictive-stress/status", get(status_handler))
        .route("/api/predictive-stress/estimate", post(estimate_handler))
        .route(
            "/api/predictive-stress/scenario-sets",
            get(list_scenario_sets_handler),
        )
        .route(
            "/api/predictive-stress/scenario-sets/refresh",
            post(refresh_scenario_set_handler),
        )
        .route(
            "/api/predictive-stress/scenario-sets/{id}",
            get(get_scenario_set_handler).delete(delete_scenario_set_handler),
        )
        .route("/api/predictive-stress/baseline", post(baseline_handler))
        .route("/api/predictive-stress/replay", post(replay_handler))
        .route("/api/predictive-stress/runs", get(list_runs_handler))
        .route(
            "/api/predictive-stress/runs/history",
            get(list_runs_history_handler),
        )
        .route(
            "/api/predictive-stress/runs/repair",
            post(repair_runs_handler),
        )
        .route(
            "/api/predictive-stress/runs/repair/revert",
            post(revert_run_repair_handler),
        )
        .route("/api/predictive-stress/runs/{id}", get(get_run_handler))
        .route(
            "/api/predictive-stress/runs/{id}/export",
            get(export_run_handler),
        )
        .route(
            "/api/predictive-stress/jobs/{job_id}",
            get(get_job_status_handler),
        )
        .route(
            "/api/predictive-stress/forecasts",
            get(list_forecasts_handler),
        )
        .route(
            "/api/predictive-stress/forecasts/outcome",
            post(record_outcome_handler),
        )
        .route_layer(from_fn_with_state(
            state,
            require_admin_predictive_middleware,
        ))
}

#[derive(Debug, Default, Deserialize)]
struct LimitQuery {
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    50
}

#[derive(Debug, Default, Deserialize)]
struct ExportQuery {
    #[serde(default = "default_export_format")]
    format: String,
}

fn default_export_format() -> String {
    "json".to_string()
}

async fn status_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Predictive Stress status")?;
    let val =
        predictive_stress_service::get_feature_status_and_budget(&state, DEFAULT_ADMIN_OWNER_ID)
            .await?;
    Ok(Json(val))
}

async fn estimate_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Result<Json<PredictiveCostEstimate>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Predictive Stress cost estimate")?;
    let input = if body.iter().all(|b| b.is_ascii_whitespace()) {
        EstimateRefreshInput {
            horizon_weeks: 1.0,
            theme_prompt: None,
            enable_search: false,
            scenario_count_target: 3,
            as_of_date: None,
        }
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("Invalid estimate request JSON: {e}")))?
    };
    let est =
        predictive_stress_service::estimate_refresh(&state, DEFAULT_ADMIN_OWNER_ID, &input).await?;
    Ok(Json(est))
}

async fn list_scenario_sets_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<LimitQuery>,
) -> Result<Json<Vec<PredictiveScenarioSetRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List scenario sets")?;
    let list =
        predictive_stress_service::list_scenario_sets(&state, DEFAULT_ADMIN_OWNER_ID, q.limit)
            .await?;
    Ok(Json(list))
}

async fn refresh_scenario_set_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<RefreshScenariosInput>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Refresh predictive scenarios")?;
    state.check_llm_limit(&ctx)?;
    let (record, job) = predictive_stress_service::refresh_scenario_set(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        &input,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({
        "scenario_set": record,
        "job": job,
    })))
}

async fn get_scenario_set_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<PredictiveScenarioSetRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read scenario set")?;
    let rec =
        predictive_stress_service::get_scenario_set(&state, DEFAULT_ADMIN_OWNER_ID, &id).await?;
    Ok(Json(rec))
}

async fn delete_scenario_set_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete scenario set")?;
    predictive_stress_service::delete_scenario_set(&state, DEFAULT_ADMIN_OWNER_ID, &id, Some(&ctx))
        .await?;
    Ok(Json(json!({ "deleted": id })))
}

async fn baseline_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<RunBaselineInput>,
) -> Result<Json<PredictiveStressRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Run predictive stress baseline")?;
    state.check_llm_limit(&ctx)?;
    let run =
        predictive_stress_service::run_baseline(&state, DEFAULT_ADMIN_OWNER_ID, &input, Some(&ctx))
            .await?;
    Ok(Json(run))
}

async fn replay_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<ReplayScenarioSetInput>,
) -> Result<Json<PredictiveStressRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Replay saved scenario set")?;
    state.check_llm_limit(&ctx)?;
    let run = predictive_stress_service::replay_scenario_set(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        &input,
        Some(&ctx),
    )
    .await?;
    Ok(Json(run))
}

async fn list_runs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<LimitQuery>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List predictive stress runs")?;
    let report = predictive_stress_service::list_runs_with_diagnostics(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        q.limit,
    )
    .await?;
    let mut resp = Json(report.runs).into_response();
    if let Ok(hv) = HeaderValue::from_str(&report.damaged_count.to_string()) {
        resp.headers_mut().insert("x-nami-damaged-runs", hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&report.degraded_seed_count.to_string()) {
        resp.headers_mut().insert("x-nami-degraded-seed-runs", hv);
    }
    Ok(resp)
}

async fn list_runs_history_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<LimitQuery>,
) -> Result<Json<PredictiveRunHistoryReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List predictive stress run history")?;
    let report = predictive_stress_service::list_runs_with_diagnostics(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        q.limit,
    )
    .await?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepairRunsBody {
    #[serde(default = "default_true_dry_run")]
    dry_run: bool,
}

fn default_true_dry_run() -> bool {
    true
}

async fn repair_runs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<RepairRunsBody>,
) -> Result<Json<PredictiveRunRepairReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Repair predictive stress run storage")?;
    let report = predictive_stress_service::repair_runs(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        body.dry_run,
        Some(&ctx),
    )
    .await?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevertRepairBody {
    backup_id: String,
}

async fn revert_run_repair_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<RevertRepairBody>,
) -> Result<Json<PredictiveRunRepairReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Revert predictive stress run repair")?;
    let report = predictive_stress_service::revert_run_repair(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        body.backup_id.trim(),
        Some(&ctx),
    )
    .await?;
    Ok(Json(report))
}

async fn get_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<PredictiveStressRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read predictive stress run")?;
    let run = predictive_stress_service::get_run(&state, DEFAULT_ADMIN_OWNER_ID, &id).await?;
    Ok(Json(run))
}

async fn export_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<ExportQuery>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Export predictive stress run")?;
    let fmt = q.format.trim().to_ascii_lowercase();
    if fmt == "csv" {
        let csv =
            predictive_stress_service::export_run_csv(&state, DEFAULT_ADMIN_OWNER_ID, &id).await?;
        let mut resp = (StatusCode::OK, csv).into_response();
        resp.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/csv; charset=utf-8"),
        );
        let safe_id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if let Ok(cd) = HeaderValue::from_str(&format!(
            "attachment; filename=\"nami_predictive_stress_{safe_id}.csv\""
        )) {
            resp.headers_mut().insert(CONTENT_DISPOSITION, cd);
        }
        Ok(resp)
    } else if fmt == "json" {
        let run = predictive_stress_service::get_run(&state, DEFAULT_ADMIN_OWNER_ID, &id).await?;
        Ok(Json(run).into_response())
    } else {
        Err(ApiError::unprocessable(format!(
            "Unsupported export format '{fmt}'; use 'json' or 'csv'."
        )))
    }
}

async fn get_job_status_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(job_id): Path<String>,
) -> Result<Json<PredictiveJobStatusRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read predictive stress job status")?;
    let job = predictive_stress_service::get_job_status(&state, DEFAULT_ADMIN_OWNER_ID, &job_id)?;
    Ok(Json(job))
}

async fn list_forecasts_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<LimitQuery>,
) -> Result<Json<ForecastsOverviewResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List predictive stress forecasts")?;
    let out = predictive_stress_service::list_forecasts_and_validation(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        q.limit,
    )
    .await?;
    Ok(Json(out))
}

async fn record_outcome_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<RecordForecastOutcomeInput>,
) -> Result<Json<ForecastsOverviewResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Record forecast outcome")?;
    let out = predictive_stress_service::record_forecast_outcome(
        &state,
        DEFAULT_ADMIN_OWNER_ID,
        &input,
        Some(&ctx),
    )
    .await?;
    Ok(Json(out))
}
