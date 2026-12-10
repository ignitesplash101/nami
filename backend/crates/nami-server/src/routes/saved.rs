use axum::extract::{Extension, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use nami_core::calendar::latest_market_date;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::validate_holdings;
use nami_core::schemas::{
    AuditEntry, CreateShareSnapshotRequest, CreateShareSnapshotResponse, PortfolioSnapshotRecord,
    PortfolioSnapshotRequest, PurgeRequest, PurgeResponse, SavePortfolioRequest,
    SaveScenarioRequest, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::Deserialize;

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError, AppJson, AppQuery};
use crate::routes::extract_context;
use crate::state::AppState;

const SHARE_TTL_DAYS: i64 = 30;
const MAX_NAME_CHARS: usize = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/saved-scenarios",
            post(save_scenario).get(list_saved_scenarios),
        )
        .route(
            "/api/saved-scenarios/{scenario_id}",
            get(get_saved_scenario).delete(delete_saved_scenario),
        )
        .route(
            "/api/saved-scenarios/{scenario_id}/json",
            get(download_saved_scenario_json),
        )
        .route("/api/shared-snapshots", post(create_shared_snapshot))
        .route("/api/shared-snapshots/{share_id}", get(get_shared_snapshot))
        .route(
            "/api/portfolios",
            post(create_portfolio).get(list_saved_portfolios),
        )
        .route(
            "/api/portfolios/{portfolio_id}/snapshots",
            post(create_portfolio_snapshot).get(list_portfolio_snapshots),
        )
        .route(
            "/api/portfolios/{portfolio_id}/snapshots/{snapshot_id}",
            get(get_portfolio_snapshot),
        )
        .route("/api/audit", get(audit_log))
        .route("/api/export", get(export_all))
        .route("/api/admin/purge", post(purge_all))
}

fn validate_record_name(name: &str) -> Result<(), ApiError> {
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Name must be between 1 and {MAX_NAME_CHARS} characters."
        )));
    }
    Ok(())
}

fn generate_share_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `POST /api/saved-scenarios` — admin-only inline persistence of a scenario run.
pub async fn save_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<SaveScenarioRequest>,
) -> Result<Json<SavedScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving scenarios")?;
    validate_record_name(&body.name)?;

    let mut full = SavedScenarioRecord {
        id: "pending".to_string(),
        name: body.name,
        tags: body.tags,
        notes: body.notes,
        created_at: Utc::now(),
        created_by: "admin".to_string(),
        owner_label: body.owner_label,
        scenario_text: body.result.scenario_text.clone(),
        portfolio_snapshot_ref: body.portfolio_snapshot_ref,
        portfolio_holdings: body.result.portfolio_holdings.clone(),
        portfolio_key: body.result.portfolio_key.clone(),
        portfolio_name: body.result.portfolio_name.clone(),
        analog_events_snapshot: body.analog_events_snapshot,
        result: body.result,
        reproducibility: body.reproducibility,
    };

    let record_id = state
        .store
        .save_scenario(&full)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "scenario.save",
            "scenario",
            Some(record_id.clone()),
            Some(&ctx),
        )
        .await;

    full.id = record_id;
    Ok(Json(full))
}

fn default_saved_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
pub struct ListSavedScenariosQuery {
    pub tag: Option<String>,
    #[serde(default = "default_saved_limit")]
    pub limit: i64,
}

/// `GET /api/saved-scenarios` — admin-only list of saved scenarios with optional tag filter.
pub async fn list_saved_scenarios(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(query): AppQuery<ListSavedScenariosQuery>,
) -> Result<Json<Vec<SavedScenarioListItem>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing saved scenarios")?;
    if !(1..=200).contains(&query.limit) {
        return Err(ApiError::bad_request("limit must be in [1, 200]."));
    }

    let items = state
        .store
        .list_scenarios(query.tag.as_deref(), query.limit as usize)
        .await
        .map_err(map_store_error)?;
    Ok(Json(items))
}

/// `GET /api/saved-scenarios/{scenario_id}` — admin-only full saved scenario record.
pub async fn get_saved_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<Json<SavedScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading saved scenarios")?;

    let rec = state
        .store
        .get_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found(format!(
            "Saved scenario {scenario_id} not found."
        )));
    };
    Ok(Json(record))
}

/// `GET /api/saved-scenarios/{scenario_id}/json` — admin-only downloadable JSON attachment.
pub async fn download_saved_scenario_json(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Downloading saved scenarios")?;

    let rec = state
        .store
        .get_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found(format!(
            "Saved scenario {scenario_id} not found."
        )));
    };

    let body = serde_json::to_string_pretty(&record)
        .map_err(|e| ApiError::internal(format!("Failed to serialize scenario JSON: {e}")))?;
    let safe_name: String = record
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let disposition =
        format!("attachment; filename=\"nami-scenario-{safe_name}-{scenario_id}.json\"");

    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(header_val) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(CONTENT_DISPOSITION, header_val);
    }
    Ok(response)
}

/// `DELETE /api/saved-scenarios/{scenario_id}` — admin-only delete returning `204 No Content`.
pub async fn delete_saved_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting saved scenarios")?;

    state
        .store
        .delete_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    state
        .audit("scenario.delete", "scenario", Some(scenario_id), Some(&ctx))
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/shared-snapshots` — admin-only creation of a 30-day read-only public share link.
pub async fn create_shared_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<CreateShareSnapshotRequest>,
) -> Result<Json<CreateShareSnapshotResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating read-only share links")?;
    validate_record_name(&body.name)?;

    let now = Utc::now();
    let expires_at = now + Duration::days(SHARE_TTL_DAYS);
    let share_id = generate_share_id();

    let record = SharedSnapshotRecord {
        share_id: share_id.clone(),
        name: body.name,
        created_at: now,
        expires_at,
        disclaimer: DISCLAIMER_SHORT.to_string(),
        result: body.result,
        analog_events_snapshot: body.analog_events_snapshot,
        reproducibility: body.reproducibility,
    };

    state
        .store
        .save_shared_snapshot(&record)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "share.create",
            "shared_snapshot",
            Some(share_id.clone()),
            Some(&ctx),
        )
        .await;

    Ok(Json(CreateShareSnapshotResponse {
        share_id,
        expires_at,
    }))
}

/// `GET /api/shared-snapshots/{share_id}` — public read-only fetch by capability token.
pub async fn get_shared_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(share_id): Path<String>,
) -> Result<Json<SharedSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    let _ = state.access_mode(&headers, Some(&ctx));

    if share_id.is_empty() || share_id.len() > 64 {
        return Err(ApiError::not_found("Shared snapshot not found."));
    }

    let rec = state
        .store
        .get_shared_snapshot(&share_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found("Shared snapshot not found or expired."));
    };
    Ok(Json(record))
}

/// `POST /api/portfolios` — admin-only create named portfolio.
pub async fn create_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<SavePortfolioRequest>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating portfolios")?;
    validate_record_name(&body.name)?;

    let mut rec = SavedPortfolioRecord {
        id: "pending".to_string(),
        name: body.name,
        description: body.description,
        created_at: Utc::now(),
        created_by: "admin".to_string(),
        owner_label: body.owner_label,
    };

    let pid = state
        .store
        .create_portfolio(&rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "portfolio.create",
            "portfolio",
            Some(pid.clone()),
            Some(&ctx),
        )
        .await;

    rec.id = pid;
    Ok(Json(rec))
}

/// `GET /api/portfolios` — admin-only list of named portfolios.
pub async fn list_saved_portfolios(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<SavedPortfolioRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing saved portfolios")?;

    let portfolios = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    Ok(Json(portfolios))
}

/// `POST /api/portfolios/{portfolio_id}/snapshots` — admin-only dated holdings snapshot
/// with future-date look-ahead guard and `validate_holdings`.
pub async fn create_portfolio_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
    AppJson(body): AppJson<PortfolioSnapshotRequest>,
) -> Result<Json<PortfolioSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating portfolio snapshots")?;

    let exists = state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?
        .is_some();
    if !exists {
        return Err(ApiError::not_found(format!(
            "Portfolio {portfolio_id} not found."
        )));
    }

    let today_effective = latest_market_date();
    if body.as_of_date > today_effective {
        return Err(ApiError::unprocessable(format!(
            "Snapshot as_of_date {} is in the future relative to the latest NYSE close ({}).",
            body.as_of_date.format("%Y-%m-%d"),
            today_effective.format("%Y-%m-%d"),
        )));
    }

    let (holdings, errors) = validate_holdings(&body.holdings);
    if !errors.is_empty() {
        return Err(ApiError::bad_request_errors(errors));
    }

    let mut snap = PortfolioSnapshotRecord {
        id: "pending".to_string(),
        portfolio_id: portfolio_id.clone(),
        as_of_date: body.as_of_date,
        holdings,
        notes: body.notes,
        created_at: Utc::now(),
        created_by: "admin".to_string(),
        owner_label: body.owner_label,
    };

    let sid = state
        .store
        .save_snapshot(&portfolio_id, &snap)
        .await
        .map_err(map_store_error)?;
    state
        .audit("snapshot.create", "snapshot", Some(sid.clone()), Some(&ctx))
        .await;

    snap.id = sid;
    Ok(Json(snap))
}

/// `GET /api/portfolios/{portfolio_id}/snapshots` — admin-only list of snapshots for a portfolio.
pub async fn list_portfolio_snapshots(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
) -> Result<Json<Vec<PortfolioSnapshotRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing portfolio snapshots")?;

    if state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?
        .is_none()
    {
        return Err(ApiError::not_found(format!(
            "Portfolio {portfolio_id} not found."
        )));
    }

    let snapshots = state
        .store
        .list_snapshots(&portfolio_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(snapshots))
}

/// `GET /api/portfolios/{portfolio_id}/snapshots/{snapshot_id}` — admin-only single snapshot read.
pub async fn get_portfolio_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path((portfolio_id, snapshot_id)): Path<(String, String)>,
) -> Result<Json<PortfolioSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading portfolio snapshots")?;

    let snap = state
        .store
        .get_snapshot(&portfolio_id, &snapshot_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = snap else {
        return Err(ApiError::not_found(format!(
            "Snapshot {snapshot_id} not found under portfolio {portfolio_id}."
        )));
    };
    Ok(Json(record))
}

fn default_audit_limit() -> i64 {
    100
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default = "default_audit_limit")]
    pub limit: i64,
}

/// `GET /api/audit` — admin-only audit log (limit in `[1, 500]`).
pub async fn audit_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(query): AppQuery<AuditQuery>,
) -> Result<Json<Vec<AuditEntry>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading the audit log")?;
    if !(1..=500).contains(&query.limit) {
        return Err(ApiError::bad_request("limit must be in [1, 500]."));
    }

    let entries = state
        .store
        .list_audit(query.limit as usize)
        .await
        .map_err(map_store_error)?;
    Ok(Json(entries))
}

/// `GET /api/export` — admin-only full saved-analytics JSON export attachment.
pub async fn export_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Exporting data")?;

    let payload = state.store.export_all().await.map_err(map_store_error)?;
    let body = serde_json::to_string_pretty(&payload)
        .map_err(|e| ApiError::internal(format!("Failed to serialize export JSON: {e}")))?;

    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response.headers_mut().insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"nami-export.json\""),
    );
    Ok(response)
}

/// `POST /api/admin/purge` — admin-only destructive purge requiring `{"confirm":"DELETE"}`.
/// Preserves the audit trail and records a trailing `admin.purge` entry.
pub async fn purge_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<PurgeRequest>,
) -> Result<Json<PurgeResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Purging data")?;
    if body.confirm != "DELETE" {
        return Err(ApiError::bad_request(
            "Confirmation required: send {\"confirm\":\"DELETE\"}.",
        ));
    }

    let counts = state.store.purge_all().await.map_err(map_store_error)?;
    state.audit("admin.purge", "all", None, Some(&ctx)).await;
    Ok(Json(counts))
}
