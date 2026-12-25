//! Strictly admin-only, feature-flagged HTTP routes for Nami Wealth Personal Planning.
//!
//! Security & boundary invariants:
//! - Router-level `require_admin_personal_wealth_middleware` enforces `require_admin`
//!   FIRST (returning `403 Forbidden` BEFORE JSON body parsing, ID resolution, or storage
//!   reads) and `PERSONAL_WEALTH_ENABLED=true` SECOND (`404 feature_disabled` when off).
//! - Every response carries `Cache-Control: no-store` and `Vary: Cookie, Authorization`.
//! - Every handler derives `(owner_id, household_id)` server-side and rejects foreign
//!   households fail-closed (`403 Forbidden`).

use axum::extract::{Extension, Path, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::NaiveDate;
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, VARY};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

use nami_core::personal_wealth::{
    CashflowAnalysisResult, CashflowEntryRecord, CashflowRuleRecord, EntityViewMode,
    FinancialGoalRecord, GoalAllocationRequest, GoalPortfolioSummary, HouseholdBalanceSheet,
    HouseholdConfigRecord, HouseholdStressSpec, ImportPreviewRecord, LiquidityRunwayResult,
    MonteCarloConfig, PersonalWealthRestoreSummary, PlanComparisonResult,
    RecurringCommitmentRecord, ReservePolicyRecord, WealthAccountRecord, WealthHistoryResponse,
    WealthInsightsResponse, WealthJobStatusRecord, WealthOverviewResponse, WealthPlanRecord,
    WealthRunRecord, WealthSnapshotRecord,
};

use crate::context::RequestContext;
use crate::errors::{ApiError, AppJson, AppQuery};
use crate::personal_wealth_service::{
    self, CreateSnapshotInput, ImportApplyInput, ImportApplyResponse, ImportPreviewInput,
    ProjectWealthInput, UpdateHouseholdInput, WealthQueryOptions, DEFAULT_PW_OWNER_ID,
};
use crate::routes::extract_context;
use crate::state::AppState;

const NO_STORE: &str = "no-store";
const PRIVATE_VARY: &str = "Cookie, Authorization";

async fn require_admin_personal_wealth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let ctx = req.extensions().get::<RequestContext>().cloned();
    if let Err(err) = state.require_admin(req.headers(), ctx.as_ref(), "Personal wealth planning") {
        return err.into_response();
    }
    if let Err(err) = personal_wealth_service::require_feature_enabled(&state) {
        return err.into_response();
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    resp.headers_mut()
        .insert(VARY, HeaderValue::from_static(PRIVATE_VARY));
    resp
}

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/personal-wealth/overview", get(overview_handler))
        .route(
            "/api/personal-wealth/household",
            get(get_household_handler).put(update_household_handler),
        )
        .route("/api/personal-wealth/net-worth", get(net_worth_handler))
        .route(
            "/api/personal-wealth/balance-sheet",
            get(balance_sheet_handler),
        )
        .route("/api/personal-wealth/history", get(history_handler))
        .route(
            "/api/personal-wealth/accounts",
            get(list_accounts_handler).post(upsert_account_handler),
        )
        .route(
            "/api/personal-wealth/accounts/{id}",
            get(get_account_handler)
                .put(update_account_handler)
                .delete(delete_account_handler),
        )
        .route(
            "/api/personal-wealth/accounts/{id}/archive",
            post(archive_account_handler),
        )
        .route(
            "/api/personal-wealth/accounts/{id}/restore",
            post(restore_account_handler),
        )
        .route(
            "/api/personal-wealth/snapshots",
            get(list_snapshots_handler).post(create_snapshot_handler),
        )
        .route(
            "/api/personal-wealth/snapshots/{id}",
            delete(delete_snapshot_handler),
        )
        .route(
            "/api/personal-wealth/snapshots/{id}/archive",
            post(archive_snapshot_handler),
        )
        .route(
            "/api/personal-wealth/snapshots/{id}/restore",
            post(restore_snapshot_handler),
        )
        .route(
            "/api/personal-wealth/imports/preview",
            post(preview_import_handler),
        )
        .route(
            "/api/personal-wealth/imports/{preview_id}/apply",
            post(apply_import_handler),
        )
        .route(
            "/api/personal-wealth/imports/{audit_id}/revert",
            post(revert_import_handler),
        )
        .route(
            "/api/personal-wealth/cashflows",
            get(list_cashflows_handler).post(upsert_cashflow_handler),
        )
        .route(
            "/api/personal-wealth/cashflows/{id}",
            delete(delete_cashflow_handler),
        )
        .route(
            "/api/personal-wealth/commitments",
            post(upsert_commitment_handler),
        )
        .route(
            "/api/personal-wealth/reserves",
            post(upsert_reserve_handler),
        )
        .route("/api/personal-wealth/rules", post(upsert_rule_handler))
        .route(
            "/api/personal-wealth/cashflows/analyze",
            get(analyze_cashflows_handler),
        )
        .route("/api/personal-wealth/runway", get(runway_handler))
        .route(
            "/api/personal-wealth/goals",
            get(list_goals_handler).post(upsert_goal_handler),
        )
        .route(
            "/api/personal-wealth/goals/evaluate",
            get(evaluate_goals_handler),
        )
        .route(
            "/api/personal-wealth/goals/{id}",
            put(update_goal_handler).delete(delete_goal_handler),
        )
        .route(
            "/api/personal-wealth/goals/{id}/archive",
            post(archive_goal_handler),
        )
        .route(
            "/api/personal-wealth/goals/{id}/restore",
            post(restore_goal_handler),
        )
        .route(
            "/api/personal-wealth/plans",
            get(list_plans_handler).post(upsert_plan_handler),
        )
        .route(
            "/api/personal-wealth/plans/compare",
            post(compare_plans_handler),
        )
        .route(
            "/api/personal-wealth/plans/{id}",
            put(update_plan_handler).delete(delete_plan_handler),
        )
        .route("/api/personal-wealth/project", post(project_handler))
        .route("/api/personal-wealth/simulate", post(simulate_handler))
        .route("/api/personal-wealth/stress", post(stress_handler))
        .route(
            "/api/personal-wealth/optimize-allocation",
            post(optimize_allocation_handler),
        )
        .route("/api/personal-wealth/insights", get(insights_handler))
        .route("/api/personal-wealth/runs", get(list_runs_handler))
        .route(
            "/api/personal-wealth/runs/{id}",
            get(get_run_handler).delete(delete_run_handler),
        )
        .route(
            "/api/personal-wealth/runs/{id}/replay",
            post(replay_run_handler),
        )
        .route("/api/personal-wealth/jobs/{job_id}", get(get_job_handler))
        .route(
            "/api/personal-wealth/jobs/{job_id}/cancel",
            post(cancel_job_handler),
        )
        .route("/api/personal-wealth/export", get(export_handler))
        .route("/api/personal-wealth/restore", post(restore_handler))
        .route_layer(from_fn_with_state(
            state,
            require_admin_personal_wealth_middleware,
        ))
}

#[derive(Debug, Default, Deserialize)]
struct WealthQueryParams {
    #[serde(default)]
    household_id: Option<String>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    as_of_date: Option<NaiveDate>,
    #[serde(default)]
    entity_view: EntityViewMode,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    horizon_months: Option<u32>,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    expected_revision: Option<u64>,
}

impl WealthQueryParams {
    fn to_options(&self) -> WealthQueryOptions {
        WealthQueryOptions {
            reporting_currency: self.reporting_currency.clone(),
            as_of_date: self.as_of_date,
            entity_view: self.entity_view,
            plan_id: self.plan_id.clone(),
            horizon_months: self.horizon_months,
        }
    }
}

/// Household named in a create-or-update request, whose fields the service reads itself so it can
/// tell an omitted field from a cleared one.
fn payload_household(payload: &Value) -> Option<&str> {
    payload.get("household_id").and_then(Value::as_str)
}

fn set_payload_id(payload: &mut Value, field: &str, id: String) {
    if let Some(fields) = payload.as_object_mut() {
        fields.insert(field.to_string(), Value::String(id));
    }
}

async fn overview_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthOverviewResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Personal wealth overview")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_overview(&state, &scope, &q.to_options()).await?,
    ))
}

async fn get_household_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<HouseholdConfigRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read household config")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::load_household_config(&state, &scope).await?,
    ))
}

async fn update_household_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<UpdateHouseholdInput>,
) -> Result<Json<HouseholdConfigRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Update household config")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        input.household_id.as_deref(),
        true,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::update_household_config(&state, &scope, &input, Some(&ctx))
            .await?,
    ))
}

async fn net_worth_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read net worth")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_net_worth_summary(&state, &scope, &q.to_options()).await?,
    ))
}

async fn balance_sheet_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<HouseholdBalanceSheet>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read balance sheet")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_balance_sheet(&state, &scope, &q.to_options()).await?,
    ))
}

async fn history_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthHistoryResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read wealth history")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_wealth_history(&state, &scope, &q.to_options()).await?,
    ))
}

async fn list_accounts_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Vec<WealthAccountRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List wealth accounts")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_accounts(&state, &scope, q.include_archived).await?,
    ))
}

async fn get_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthAccountRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::get_account(&state, &scope, &id).await?,
    ))
}

async fn upsert_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<WealthAccountRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Create wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_account(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn update_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(mut input): AppJson<Value>,
) -> Result<Json<WealthAccountRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Update wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    set_payload_id(&mut input, "account_id", id);
    Ok(Json(
        personal_wealth_service::upsert_account(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn archive_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthAccountRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Archive wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_account_archived(
            &state,
            &scope,
            &id,
            true,
            q.expected_revision,
            Some(&ctx),
        )
        .await?,
    ))
}

async fn restore_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthAccountRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Restore wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_account_archived(
            &state,
            &scope,
            &id,
            false,
            q.expected_revision,
            Some(&ctx),
        )
        .await?,
    ))
}

async fn delete_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete wealth account")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted = personal_wealth_service::delete_account(
        &state,
        &scope,
        &id,
        q.confirm,
        q.expected_revision,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({ "deleted": deleted, "account_id": id })))
}

async fn list_snapshots_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Vec<WealthSnapshotRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List wealth snapshots")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_snapshots(&state, &scope, q.include_archived).await?,
    ))
}

async fn create_snapshot_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<CreateSnapshotInput>,
) -> Result<Json<WealthSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Create wealth snapshot")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        input.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::create_snapshot(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn archive_snapshot_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Archive snapshot")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_snapshot_archived(&state, &scope, &id, true, Some(&ctx))
            .await?,
    ))
}

async fn restore_snapshot_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Restore snapshot")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_snapshot_archived(&state, &scope, &id, false, Some(&ctx))
            .await?,
    ))
}

async fn delete_snapshot_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete snapshot")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted =
        personal_wealth_service::delete_snapshot(&state, &scope, &id, q.confirm, Some(&ctx))
            .await?;
    Ok(Json(json!({ "deleted": deleted, "snapshot_id": id })))
}

async fn preview_import_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<ImportPreviewInput>,
) -> Result<Json<ImportPreviewRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Preview wealth import")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        input.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::preview_import(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn apply_import_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(preview_id): Path<String>,
    AppJson(mut input): AppJson<ImportApplyInput>,
) -> Result<Json<ImportApplyResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Apply wealth import")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        input.household_id.as_deref(),
        false,
    )
    .await?;
    input.preview_id = preview_id;
    Ok(Json(
        personal_wealth_service::apply_import(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn revert_import_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(audit_id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Revert wealth import")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::revert_import(&state, &scope, &audit_id, Some(&ctx)).await?,
    ))
}

async fn list_cashflows_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List cashflows")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_cashflows_bundle_json(&state, &scope).await?,
    ))
}

async fn upsert_cashflow_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<CashflowEntryRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Record cashflow")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_cashflow_entry(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn delete_cashflow_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete cashflow")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted = personal_wealth_service::delete_cashflow_doc(
        &state,
        &scope,
        &id,
        q.confirm,
        q.expected_revision,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({ "deleted": deleted, "id": id })))
}

async fn upsert_commitment_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<RecurringCommitmentRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Save recurring commitment")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_commitment(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn upsert_reserve_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<ReservePolicyRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Save reserve policy")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_reserve(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn upsert_rule_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<CashflowRuleRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Save classification rule")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_cashflow_rule(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn analyze_cashflows_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<CashflowAnalysisResult>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Analyze cashflows")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_cashflow_analysis(&state, &scope, &q.to_options()).await?,
    ))
}

async fn runway_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<LiquidityRunwayResult>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Compute liquidity runway")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_runway(&state, &scope, &q.to_options()).await?,
    ))
}

async fn list_goals_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Vec<FinancialGoalRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List financial goals")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_goals(&state, &scope, q.include_archived).await?,
    ))
}

async fn evaluate_goals_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<GoalPortfolioSummary>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Evaluate financial goals")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::evaluate_household_goals(&state, &scope, &q.to_options()).await?,
    ))
}

async fn upsert_goal_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<FinancialGoalRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Create financial goal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_goal(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn update_goal_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(mut input): AppJson<Value>,
) -> Result<Json<FinancialGoalRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Update financial goal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    set_payload_id(&mut input, "goal_id", id);
    Ok(Json(
        personal_wealth_service::upsert_goal(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn archive_goal_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<FinancialGoalRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Archive goal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_goal_archived(&state, &scope, &id, true, Some(&ctx)).await?,
    ))
}

async fn restore_goal_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<FinancialGoalRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Restore goal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::set_goal_archived(&state, &scope, &id, false, Some(&ctx)).await?,
    ))
}

async fn delete_goal_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete goal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted = personal_wealth_service::delete_goal(
        &state,
        &scope,
        &id,
        q.confirm,
        q.expected_revision,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({ "deleted": deleted, "goal_id": id })))
}

async fn list_plans_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Vec<WealthPlanRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List wealth plans")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_plans(&state, &scope, q.include_archived).await?,
    ))
}

async fn upsert_plan_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<Value>,
) -> Result<Json<WealthPlanRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Create wealth plan")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::upsert_plan(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn update_plan_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(mut input): AppJson<Value>,
) -> Result<Json<WealthPlanRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Update wealth plan")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        payload_household(&input),
        false,
    )
    .await?;
    set_payload_id(&mut input, "plan_id", id);
    Ok(Json(
        personal_wealth_service::upsert_plan(&state, &scope, &input, Some(&ctx)).await?,
    ))
}

async fn delete_plan_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete wealth plan")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted = personal_wealth_service::delete_plan(
        &state,
        &scope,
        &id,
        q.confirm,
        q.expected_revision,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({ "deleted": deleted, "plan_id": id })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComparePlansBody {
    #[serde(default)]
    household_id: Option<String>,
    baseline_plan_id: String,
    comparison_plan_id: String,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    horizon_months: Option<u32>,
}

async fn compare_plans_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ComparePlansBody>,
) -> Result<Json<PlanComparisonResult>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Compare wealth plans")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        body.household_id.as_deref(),
        false,
    )
    .await?;
    let opts = WealthQueryOptions {
        reporting_currency: body.reporting_currency,
        horizon_months: body.horizon_months,
        ..Default::default()
    };
    Ok(Json(
        personal_wealth_service::compare_household_plans(
            &state,
            &scope,
            &body.baseline_plan_id,
            &body.comparison_plan_id,
            &opts,
        )
        .await?,
    ))
}

async fn project_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(input): AppJson<ProjectWealthInput>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Project wealth")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        input.household_id.as_deref(),
        false,
    )
    .await?;
    let (res, saved_run_id) =
        personal_wealth_service::project_wealth(&state, &scope, &input, Some(&ctx)).await?;
    Ok(Json(json!({ "result": res, "saved_run_id": saved_run_id })))
}

async fn simulate_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
    AppJson(config): AppJson<MonteCarloConfig>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Simulate wealth paths")?;
    state.check_llm_limit(&ctx)?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let (res, job, saved_run_id) =
        personal_wealth_service::simulate_wealth_paths(&state, &scope, &config, Some(&ctx)).await?;
    Ok(Json(json!({
        "result": res,
        "job": job,
        "saved_run_id": saved_run_id,
    })))
}

async fn stress_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
    AppJson(spec): AppJson<HouseholdStressSpec>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Stress household")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let (res, saved_run_id) =
        personal_wealth_service::stress_household(&state, &scope, &spec, Some(&ctx)).await?;
    Ok(Json(json!({ "result": res, "saved_run_id": saved_run_id })))
}

async fn optimize_allocation_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
    AppJson(req): AppJson<GoalAllocationRequest>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Goal-aware allocation proposal")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let (res, saved_run_id) =
        personal_wealth_service::propose_goal_allocation(&state, &scope, &req, Some(&ctx)).await?;
    Ok(Json(json!({ "result": res, "saved_run_id": saved_run_id })))
}

async fn insights_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthInsightsResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Wealth insights")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::compute_insights(&state, &scope, &q.to_options()).await?,
    ))
}

async fn list_runs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Vec<WealthRunRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "List wealth runs")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::list_saved_runs(&state, &scope, q.limit.unwrap_or(50)).await?,
    ))
}

async fn get_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read wealth run")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::get_saved_run(&state, &scope, &id).await?,
    ))
}

async fn delete_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Delete wealth run")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let deleted =
        personal_wealth_service::delete_saved_run(&state, &scope, &id, q.confirm, Some(&ctx))
            .await?;
    Ok(Json(json!({ "deleted": deleted, "run_id": id })))
}

async fn replay_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Replay wealth run")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::replay_saved_run(&state, &scope, &id, Some(&ctx)).await?,
    ))
}

async fn get_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(job_id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthJobStatusRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Read wealth job status")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(personal_wealth_service::get_job_status(
        &state, &scope, &job_id,
    )?))
}

async fn cancel_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(job_id): Path<String>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Json<WealthJobStatusRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Cancel wealth job")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    Ok(Json(personal_wealth_service::cancel_job(
        &state, &scope, &job_id,
    )?))
}

async fn export_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Export wealth report")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        false,
    )
    .await?;
    let fmt = q.format.as_deref().unwrap_or("json");
    let (content_type, body, _) = personal_wealth_service::export_wealth_report(
        &state,
        &scope,
        &q.to_options(),
        fmt,
        Some(&ctx),
    )
    .await?;
    let ext_name = match fmt.to_ascii_lowercase().as_str() {
        "csv" => "csv",
        "markdown" | "md" => "md",
        _ => "json",
    };
    let mut resp = (StatusCode::OK, body).into_response();
    if let Ok(ct) = HeaderValue::from_str(&content_type) {
        resp.headers_mut().insert(CONTENT_TYPE, ct);
    }
    if let Ok(cd) = HeaderValue::from_str(&format!(
        "attachment; filename=\"nami_wealth_report.{ext_name}\""
    )) {
        resp.headers_mut().insert(CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

async fn restore_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(q): AppQuery<WealthQueryParams>,
    AppJson(bundle): AppJson<Value>,
) -> Result<Json<PersonalWealthRestoreSummary>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Restore wealth backup")?;
    let scope = personal_wealth_service::resolve_principal_scope(
        &state,
        DEFAULT_PW_OWNER_ID,
        q.household_id.as_deref(),
        true,
    )
    .await?;
    Ok(Json(
        personal_wealth_service::restore_household_backup(&state, &scope, &bundle, Some(&ctx))
            .await?,
    ))
}
