//! Strictly admin-only Wealth Management, Multi-Asset MTM, Portfolio Groups, Tagging,
//! Instrument Proxies, Performance/Transactions, Risk Deep-Dive, Reverse Stress,
//! Optimization Drift, What-If Simulation, Reconciliation, and Household Reporting routes.
//!
//! Security invariant: EVERY handler in this module calls `state.require_admin(...)` as its
//! first authorization check and returns `403 Forbidden` to free/visitor callers. Zero
//! wealth-management functionality is exposed to unauthenticated visitors.

use std::collections::HashMap;

use axum::extract::{Extension, Path, Query, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use http::HeaderMap;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{json, Value};

use nami_core::schemas::{PortfolioHoldingsMode, PortfolioOptimizeResponse, SavedPortfolioRecord};
use nami_core::wealth::{
    AllocationDriftResponse, GroupSnapshotRecord, HouseholdMigrationReport, InstrumentRecord,
    PerformanceAnalyticsResponse, PortfolioGroupKind, PortfolioGroupRecord,
    PortfolioValuationResponse, PositionRecord, ReconciliationReport, ReverseStressRequest,
    ReverseStressResponse, RiskAnalyticsResponse, SavedOptimizationRecord, ShareRoundingMode,
    TagDefinition, TagOverlapMode, TagRuleRecord, TransactionRecord, UnifiedPortfolioSelector,
    WhatIfAction, WhatIfScenarioRecord,
};

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError, AppJson};
use crate::routes::extract_context;
use crate::state::AppState;
use crate::wealth_service::{
    self, GroupUpsertInput, ReconcileRequestInput, StressMatrixRow, TagAnalyticsResponse,
    WhatIfSimulationResponse,
};

/// Defense-in-depth middleware: reject non-admin visitors with 403 Forbidden BEFORE
/// Axum deserializes any JSON body so visitors never observe schema validation errors.
async fn require_admin_wealth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    let ctx = req.extensions().get::<RequestContext>().cloned();
    if let Err(err) = state.require_admin(req.headers(), ctx.as_ref(), "Admin wealth platform") {
        return err.into_response();
    }
    next.run(req).await
}

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        // Portfolio lifecycle & multi-asset positions (Phases 2 & 3)
        .route(
            "/api/portfolios/saved/{id}/duplicate",
            post(duplicate_portfolio_handler),
        )
        .route(
            "/api/portfolios/saved/{id}/archive",
            post(archive_portfolio_handler),
        )
        .route(
            "/api/portfolios/saved/{id}/restore",
            post(restore_portfolio_handler),
        )
        .route(
            "/api/portfolios/saved/{id}/positions",
            post(upsert_position_handler),
        )
        .route(
            "/api/portfolios/saved/{id}/positions/bulk",
            post(bulk_positions_handler),
        )
        .route(
            "/api/portfolios/saved/{id}/positions/{position_id}",
            put(update_position_handler).delete(delete_position_handler),
        )
        // Portfolio groups & group snapshots (Phase 3)
        .route("/api/groups", get(list_groups).post(create_group))
        .route("/api/groups/preview", post(preview_group))
        .route("/api/groups/compare", post(compare_groups))
        .route(
            "/api/groups/{id}",
            get(get_group).put(update_group).delete(delete_group),
        )
        .route(
            "/api/groups/{id}/snapshots",
            get(list_group_snapshots).post(save_group_snapshot),
        )
        // First-class tags & dynamic auto-classification rules (Phase 4)
        .route("/api/tags", get(list_tags).post(upsert_tag))
        .route("/api/tags/{id}", delete(delete_tag))
        .route("/api/tags/merge", post(merge_tags))
        .route("/api/tags/bulk-assign", post(bulk_assign_tags))
        .route("/api/tags/analyze", post(analyze_tags))
        .route("/api/tag-rules", get(list_tag_rules).post(upsert_tag_rule))
        .route("/api/tag-rules/{id}", delete(delete_tag_rule))
        // Multicurrency MTM valuation & coverage (Phase 5)
        .route("/api/valuation/mtm", post(valuation_mtm))
        // Instrument registry & risk proxies (Phase 6)
        .route(
            "/api/instruments",
            get(list_instruments).post(upsert_instrument),
        )
        .route("/api/instruments/{id}", delete(delete_instrument))
        // Transactions ledger & performance analytics (Phase 8)
        .route(
            "/api/transactions",
            get(list_transactions).post(create_transaction),
        )
        .route("/api/transactions/import", post(import_transactions))
        .route("/api/transactions/{id}", delete(delete_transaction))
        .route("/api/performance", post(performance_analytics))
        // Enhanced risk analytics, reverse stress, scenario matrix (Phases 9 & 10)
        .route("/api/risk/analytics", post(risk_analytics))
        .route("/api/stress/reverse", post(reverse_stress))
        .route("/api/stress/matrix", post(stress_matrix))
        // Saved optimizations, allocation drift, save target (Phase 11)
        .route(
            "/api/optimizations",
            get(list_optimizations).post(save_optimization),
        )
        .route(
            "/api/optimizations/{id}",
            get(get_optimization).delete(delete_optimization),
        )
        .route("/api/optimizations/{id}/drift", post(optimization_drift))
        .route(
            "/api/optimizations/{id}/save-target",
            post(save_optimization_target),
        )
        // What-If workspace (Phase 12)
        .route("/api/what-if/simulate", post(simulate_what_if))
        .route("/api/what-if", get(list_what_ifs).post(save_what_if))
        .route("/api/what-if/{id}", get(get_what_if).delete(delete_what_if))
        // Data sync & reconciliation (Phase 13) + non-destructive household migration
        .route("/api/reconcile", post(reconcile_portfolio))
        .route(
            "/api/wealth/migration/preview",
            post(preview_household_migration_handler),
        )
        .route(
            "/api/wealth/migration/apply",
            post(apply_household_migration_handler),
        )
        .route(
            "/api/wealth/migration/revert",
            post(revert_household_migration_handler),
        )
        // Household balance sheet & report (Phases 7 & 14)
        .route("/api/reports/household", post(household_report))
        .route_layer(from_fn_with_state(state, require_admin_wealth_middleware))
}

// ============================================================================
// Portfolio Lifecycle & Multi-Asset Positions
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DuplicatePortfolioBody {
    #[serde(default)]
    name: Option<String>,
}

async fn duplicate_portfolio_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    body: Option<Json<DuplicatePortfolioBody>>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio duplication")?;
    let name = body.and_then(|Json(b)| b.name);
    let rec = wealth_service::duplicate_portfolio(&state, &id, name, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn archive_portfolio_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio archival")?;
    let rec = wealth_service::set_portfolio_archived(&state, &id, true, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn restore_portfolio_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio restore")?;
    let rec = wealth_service::set_portfolio_archived(&state, &id, false, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn upsert_position_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(pos): AppJson<PositionRecord>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Position management")?;
    let rec = wealth_service::upsert_portfolio_position(&state, &id, pos, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn update_position_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path((id, position_id)): Path<(String, String)>,
    AppJson(mut pos): AppJson<PositionRecord>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Position management")?;
    pos.position_id = position_id;
    let rec = wealth_service::upsert_portfolio_position(&state, &id, pos, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn delete_position_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path((id, position_id)): Path<(String, String)>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Position deletion")?;
    let rec =
        wealth_service::remove_portfolio_position(&state, &id, &position_id, Some(&ctx)).await?;
    Ok(Json(rec))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkPositionsBody {
    positions: Vec<PositionRecord>,
}

async fn bulk_positions_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(body): AppJson<BulkPositionsBody>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Bulk position update")?;
    let mut rec = None;
    for pos in body.positions {
        rec = Some(wealth_service::upsert_portfolio_position(&state, &id, pos, Some(&ctx)).await?);
    }
    let out = match rec {
        Some(r) => r,
        None => state
            .store
            .get_portfolio(&id)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| ApiError::not_found(format!("Saved portfolio '{id}' not found.")))?,
    };
    Ok(Json(out))
}

// ============================================================================
// Portfolio Groups & Snapshots
// ============================================================================

async fn list_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<PortfolioGroupRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio groups")?;
    let groups = state.store.list_groups().await.map_err(map_store_error)?;
    Ok(Json(groups))
}

async fn get_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<PortfolioGroupRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio groups")?;
    let rec = state
        .store
        .get_group(&id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Portfolio group '{id}' not found.")))?;
    Ok(Json(rec))
}

async fn create_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<GroupUpsertInput>,
) -> Result<Json<PortfolioGroupRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating portfolio groups")?;
    let rec = wealth_service::create_portfolio_group(&state, body, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn update_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    AppJson(body): AppJson<GroupUpsertInput>,
) -> Result<Json<PortfolioGroupRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Updating portfolio groups")?;
    let rec = wealth_service::update_portfolio_group(&state, &id, body, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn delete_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting portfolio groups")?;
    let snaps = state
        .store
        .delete_group(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "group.delete",
            "portfolio_group",
            Some(id.clone()),
            Some(&ctx),
        )
        .await;
    Ok(Json(json!({ "deleted": id, "deleted_snapshots": snaps })))
}

async fn preview_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<GroupUpsertInput>,
) -> Result<Json<PortfolioValuationResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Previewing portfolio groups")?;
    // Build a temporary selector without persisting the group
    let selector = match body.kind {
        PortfolioGroupKind::Static => {
            let all_groups = state.store.list_groups().await.map_err(map_store_error)?;
            let temp = PortfolioGroupRecord {
                id: "__preview__".to_string(),
                name: body.name.clone(),
                description: body.description.clone(),
                kind: PortfolioGroupKind::Static,
                member_portfolio_ids: body.member_portfolio_ids,
                member_group_ids: body.member_group_ids,
                excluded_portfolio_ids: body.excluded_portfolio_ids,
                dynamic_rule: None,
                benchmark: body.benchmark,
                reporting_currency: body
                    .reporting_currency
                    .clone()
                    .unwrap_or_else(|| "USD".to_string()),
                objectives: String::new(),
                risk_limits: IndexMap::new(),
                tags: body.tags,
                optimization_constraints: None,
                is_default: false,
                sort_order: 0,
                archived: false,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            let leaf_ids =
                nami_core::wealth::resolve_static_group_portfolio_ids(&temp, &all_groups);
            UnifiedPortfolioSelector {
                portfolio_ids: leaf_ids,
                portfolio_name: Some(body.name),
                reporting_currency: body.reporting_currency,
                include_proxies: true,
                ..Default::default()
            }
        }
        PortfolioGroupKind::Dynamic => UnifiedPortfolioSelector {
            tag_filter: body.dynamic_rule,
            portfolio_name: Some(body.name),
            reporting_currency: body.reporting_currency,
            include_proxies: true,
            ..Default::default()
        },
    };
    let (_, val) = wealth_service::evaluate_selector_mtm(&state, &selector, HashMap::new()).await?;
    Ok(Json(val))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveGroupSnapshotBody {
    #[serde(default)]
    notes: String,
}

async fn save_group_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    body: Option<Json<SaveGroupSnapshotBody>>,
) -> Result<Json<GroupSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving group snapshots")?;
    let notes = body.map(|Json(b)| b.notes).unwrap_or_default();
    let rec = wealth_service::save_group_snapshot_now(&state, &id, notes, Some(&ctx)).await?;
    Ok(Json(rec))
}

async fn list_group_snapshots(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<GroupSnapshotRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing group snapshots")?;
    let snaps = state
        .store
        .list_group_snapshots(&id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(snaps))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareGroupsBody {
    selectors: Vec<UnifiedPortfolioSelector>,
}

async fn compare_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<CompareGroupsBody>,
) -> Result<Json<Vec<PortfolioValuationResponse>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Comparing portfolios and groups")?;
    let mut out = Vec::with_capacity(body.selectors.len());
    for sel in body.selectors.iter().take(10) {
        let (_, val) = wealth_service::evaluate_selector_mtm(&state, sel, HashMap::new()).await?;
        out.push(val);
    }
    Ok(Json(out))
}

// ============================================================================
// Tags & Dynamic Rules
// ============================================================================

async fn list_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag catalog")?;
    let tags = state.store.list_tags().await.map_err(map_store_error)?;
    Ok(Json(json!({
        "tags": tags,
        "categories": wealth_service::standard_tag_categories(),
    })))
}

async fn upsert_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut tag): AppJson<TagDefinition>,
) -> Result<Json<TagDefinition>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag management")?;
    if tag.name.trim().is_empty() {
        return Err(ApiError::bad_request("Tag name cannot be empty."));
    }
    tag.updated_at = Utc::now();
    let id = state.store.save_tag(&tag).await.map_err(map_store_error)?;
    tag.id = id.clone();
    state.audit("tag.upsert", "tag", Some(id), Some(&ctx)).await;
    Ok(Json(tag))
}

async fn delete_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag deletion")?;
    state.store.delete_tag(&id).await.map_err(map_store_error)?;
    state
        .audit("tag.delete", "tag", Some(id.clone()), Some(&ctx))
        .await;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeTagsBody {
    source_tag: String,
    target_tag: String,
}

async fn merge_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<MergeTagsBody>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Merging tags")?;
    let updated = wealth_service::merge_tags_across_workspace(
        &state,
        &body.source_tag,
        &body.target_tag,
        Some(&ctx),
    )
    .await?;
    Ok(Json(json!({
        "merged_from": body.source_tag,
        "merged_into": body.target_tag,
        "updated_portfolios": updated,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkAssignTagsBody {
    portfolio_id: String,
    #[serde(default)]
    position_ids: Vec<String>,
    #[serde(default)]
    add_tags: Vec<String>,
    #[serde(default)]
    remove_tags: Vec<String>,
}

async fn bulk_assign_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<BulkAssignTagsBody>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Bulk tagging")?;
    let rec = wealth_service::bulk_assign_tags_to_positions(
        &state,
        &body.portfolio_id,
        &body.position_ids,
        &body.add_tags,
        &body.remove_tags,
        Some(&ctx),
    )
    .await?;
    Ok(Json(rec))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalyzeTagsBody {
    selector: UnifiedPortfolioSelector,
    #[serde(default)]
    mode: TagOverlapMode,
    #[serde(default)]
    category_prefix: Option<String>,
}

async fn analyze_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<AnalyzeTagsBody>,
) -> Result<Json<TagAnalyticsResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag exposure analysis")?;
    let resp = wealth_service::analyze_holdings_by_tags(
        &state,
        &body.selector,
        body.mode,
        body.category_prefix.as_deref(),
    )
    .await?;
    Ok(Json(resp))
}

async fn list_tag_rules(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<TagRuleRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag classification rules")?;
    let rules = state
        .store
        .list_tag_rules()
        .await
        .map_err(map_store_error)?;
    Ok(Json(rules))
}

async fn upsert_tag_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut rule): AppJson<TagRuleRecord>,
) -> Result<Json<TagRuleRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Tag classification rules")?;
    rule.updated_at = Utc::now();
    let id = state
        .store
        .save_tag_rule(&rule)
        .await
        .map_err(map_store_error)?;
    rule.id = id.clone();
    state
        .audit("tag_rule.upsert", "tag_rule", Some(id), Some(&ctx))
        .await;
    Ok(Json(rule))
}

async fn delete_tag_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting tag rules")?;
    state
        .store
        .delete_tag_rule(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit("tag_rule.delete", "tag_rule", Some(id.clone()), Some(&ctx))
        .await;
    Ok(Json(json!({ "deleted": id })))
}

// ============================================================================
// MTM Valuation & Instruments
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValuationMtmBody {
    #[serde(flatten)]
    selector: UnifiedPortfolioSelector,
    #[serde(default)]
    manual_fx_usd_per_unit: HashMap<String, f64>,
}

async fn valuation_mtm(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ValuationMtmBody>,
) -> Result<Json<PortfolioValuationResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio MTM valuation")?;
    let (_, val) =
        wealth_service::evaluate_selector_mtm(&state, &body.selector, body.manual_fx_usd_per_unit)
            .await?;
    Ok(Json(val))
}

async fn list_instruments(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<InstrumentRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Instrument registry")?;
    let list = wealth_service::list_merged_instruments(&state).await?;
    Ok(Json(list))
}

async fn upsert_instrument(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut rec): AppJson<InstrumentRecord>,
) -> Result<Json<InstrumentRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Instrument & proxy management")?;
    rec.custom = true;
    rec.updated_at = Utc::now();
    let id = state
        .store
        .save_instrument(&rec)
        .await
        .map_err(map_store_error)?;
    rec.instrument_id = id.clone();
    state
        .audit("instrument.upsert", "instrument", Some(id), Some(&ctx))
        .await;
    Ok(Json(rec))
}

async fn delete_instrument(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Instrument deletion")?;
    state
        .store
        .delete_instrument(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "instrument.delete",
            "instrument",
            Some(id.clone()),
            Some(&ctx),
        )
        .await;
    Ok(Json(json!({ "deleted": id })))
}

// ============================================================================
// Transactions & Performance
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct TxListQuery {
    portfolio_id: Option<String>,
}

async fn list_transactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Query(q): Query<TxListQuery>,
) -> Result<Json<Vec<TransactionRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Transactions ledger")?;
    let txs = state
        .store
        .list_transactions(q.portfolio_id.as_deref())
        .await
        .map_err(map_store_error)?;
    Ok(Json(txs))
}

async fn create_transaction(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut tx): AppJson<TransactionRecord>,
) -> Result<Json<TransactionRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Recording transactions")?;
    wealth_service::check_transaction(&tx).map_err(ApiError::unprocessable)?;
    // Idempotency dedup check
    if let Some(ref key) = tx.idempotency_key {
        let existing = state
            .store
            .list_transactions(Some(&tx.portfolio_id))
            .await
            .map_err(map_store_error)?;
        if let Some(dup) = existing
            .into_iter()
            .find(|e| e.idempotency_key.as_deref() == Some(key.as_str()))
        {
            return Ok(Json(dup));
        }
    }
    tx.created_at = Utc::now();
    let id = state
        .store
        .save_transaction(&tx)
        .await
        .map_err(map_store_error)?;
    tx.id = id.clone();
    state
        .audit("transaction.create", "transaction", Some(id), Some(&ctx))
        .await;
    Ok(Json(tx))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportTransactionsBody {
    transactions: Vec<TransactionRecord>,
}

async fn import_transactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ImportTransactionsBody>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Importing transactions")?;
    for (i, tx) in body.transactions.iter().enumerate() {
        wealth_service::check_transaction(tx)
            .map_err(|e| ApiError::unprocessable(format!("Row {}: {e}", i + 1)))?;
    }
    let existing = state
        .store
        .list_transactions(None)
        .await
        .map_err(map_store_error)?;
    let mut seen_keys: std::collections::HashSet<String> = existing
        .into_iter()
        .filter_map(|t| t.idempotency_key)
        .collect();
    let mut imported = 0_usize;
    let mut skipped = 0_usize;
    for mut tx in body.transactions {
        if let Some(ref k) = tx.idempotency_key {
            if !seen_keys.insert(k.clone()) {
                skipped += 1;
                continue;
            }
        }
        tx.created_at = Utc::now();
        let _ = state
            .store
            .save_transaction(&tx)
            .await
            .map_err(map_store_error)?;
        imported += 1;
    }
    state
        .audit("transaction.import", "transaction", None, Some(&ctx))
        .await;
    Ok(Json(
        json!({ "imported": imported, "skipped_duplicates": skipped }),
    ))
}

async fn delete_transaction(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting transactions")?;
    state
        .store
        .delete_transaction(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "transaction.delete",
            "transaction",
            Some(id.clone()),
            Some(&ctx),
        )
        .await;
    Ok(Json(json!({ "deleted": id })))
}

async fn performance_analytics(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(selector): AppJson<UnifiedPortfolioSelector>,
) -> Result<Json<PerformanceAnalyticsResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Performance analytics")?;
    let resp = wealth_service::compute_selector_performance(&state, &selector).await?;
    Ok(Json(resp))
}

// ============================================================================
// Risk Deep-Dive, Reverse Stress & Stress Comparison Matrix
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RiskAnalyticsBody {
    #[serde(flatten)]
    selector: UnifiedPortfolioSelector,
    #[serde(default = "default_var_horizon")]
    var_horizon_weeks: f64,
}

fn default_var_horizon() -> f64 {
    4.0
}

async fn risk_analytics(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<RiskAnalyticsBody>,
) -> Result<Json<RiskAnalyticsResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio risk analytics")?;
    let resp =
        wealth_service::compute_selector_risk(&state, &body.selector, body.var_horizon_weeks)
            .await?;
    Ok(Json(resp))
}

async fn reverse_stress(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(req): AppJson<ReverseStressRequest>,
) -> Result<Json<ReverseStressResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reverse stress testing")?;
    let resp = wealth_service::run_selector_reverse_stress(&state, &req).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StressMatrixBody {
    selectors: Vec<UnifiedPortfolioSelector>,
}

async fn stress_matrix(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<StressMatrixBody>,
) -> Result<Json<Vec<StressMatrixRow>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Stress comparison matrix")?;
    let rows = wealth_service::compute_stress_comparison_matrix(&state, &body.selectors).await?;
    Ok(Json(rows))
}

// ============================================================================
// Saved Optimizations, Drift & Save Target
// ============================================================================

async fn list_optimizations(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<SavedOptimizationRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saved optimizations")?;
    let mut list = state
        .store
        .list_optimizations()
        .await
        .map_err(map_store_error)?;
    for rec in &mut list {
        nami_math::revalidate_saved_optimization(&mut rec.response);
    }
    Ok(Json(list))
}

async fn get_optimization(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<SavedOptimizationRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saved optimizations")?;
    let mut rec = state
        .store
        .get_optimization(&id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Saved optimization '{id}' not found.")))?;
    nami_math::revalidate_saved_optimization(&mut rec.response);
    Ok(Json(rec))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveOptimizationBody {
    name: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    portfolio_id: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
    response: PortfolioOptimizeResponse,
}

async fn save_optimization(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut body): AppJson<SaveOptimizationBody>,
) -> Result<Json<SavedOptimizationRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving optimization runs")?;
    nami_math::revalidate_saved_optimization(&mut body.response);
    if !body.response.trade_ready.unwrap_or(body.response.feasible)
        || body.response.is_relaxed_illustration.unwrap_or(false)
    {
        return Err(ApiError::unprocessable(format!(
            "Cannot save '{}' because the optimization is not trade-ready ({}).",
            body.name.trim(),
            body.response
                .conflicting_constraints
                .first()
                .cloned()
                .unwrap_or_else(|| body.response.solver_status.clone())
        )));
    }
    let mut rec = SavedOptimizationRecord {
        id: String::new(),
        name: body.name.trim().to_string(),
        notes: body.notes,
        tags: body.tags,
        selector_label: body.response.portfolio_name.clone(),
        portfolio_id: body.portfolio_id,
        group_id: body.group_id,
        reporting_currency: body
            .response
            .reporting_currency
            .clone()
            .unwrap_or_else(|| "USD".to_string()),
        target_weights: body.response.optimized.holdings.clone(),
        executable_plan: body.response.executable_plan.clone(),
        response: body.response,
        created_at: Utc::now(),
    };
    let id = state
        .store
        .save_optimization(&rec)
        .await
        .map_err(map_store_error)?;
    rec.id = id.clone();
    state
        .audit("optimization.save", "optimization", Some(id), Some(&ctx))
        .await;
    Ok(Json(rec))
}

async fn delete_optimization(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting saved optimizations")?;
    state
        .store
        .delete_optimization(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "optimization.delete",
            "optimization",
            Some(id.clone()),
            Some(&ctx),
        )
        .await;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DriftBody {
    #[serde(default)]
    rounding_mode: ShareRoundingMode,
}

async fn optimization_drift(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    body: Option<Json<DriftBody>>,
) -> Result<Json<AllocationDriftResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Allocation drift tracking")?;
    let mode = body.map(|Json(b)| b.rounding_mode).unwrap_or_default();
    let resp = wealth_service::compute_saved_optimization_drift(&state, &id, mode).await?;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveTargetBody {
    #[serde(default)]
    name: Option<String>,
}

async fn save_optimization_target(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
    body: Option<Json<SaveTargetBody>>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving target portfolio")?;
    let mut opt = state
        .store
        .get_optimization(&id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Saved optimization '{id}' not found.")))?;
    nami_math::revalidate_saved_optimization(&mut opt.response);
    if !opt.response.trade_ready.unwrap_or(opt.response.feasible)
        || opt.response.is_relaxed_illustration.unwrap_or(false)
    {
        return Err(ApiError::unprocessable(format!(
            "Optimization '{}' is not trade-ready ({}) and cannot be saved as a target portfolio.",
            opt.name,
            opt.response
                .conflicting_constraints
                .first()
                .cloned()
                .unwrap_or_else(|| opt.response.solver_status.clone())
        )));
    }
    let now = Utc::now();
    let target_name = body
        .and_then(|Json(b)| b.name)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{} — Target", opt.name));
    let mut rec = SavedPortfolioRecord {
        id: String::new(),
        name: target_name,
        description: format!(
            "Proposed target allocation saved from optimization '{}'.",
            opt.name
        ),
        created_at: now,
        updated_at: Some(now),
        created_by: "admin".to_string(),
        owner_label: None,
        holdings_mode: PortfolioHoldingsMode::Weights,
        holdings: opt.target_weights,
        position_quantities: None,
        positions: Vec::new(),
        benchmark: opt.response.benchmark_ticker,
        default_nav: opt.response.portfolio_nav,
        reporting_currency: Some(opt.reporting_currency),
        tags: vec!["target-proposal".to_string()],
        is_default: false,
        archived: false,
        account: None,
        brokerage: None,
        tax_wrapper: None,
        sort_order: 0,
        portfolio_role: nami_core::wealth::PortfolioRole::TargetProposal,
    };
    let pid = state
        .store
        .create_portfolio(&rec)
        .await
        .map_err(map_store_error)?;
    rec.id = pid.clone();
    state
        .audit(
            "optimization.save_target",
            "portfolio",
            Some(pid),
            Some(&ctx),
        )
        .await;
    Ok(Json(rec))
}

// ============================================================================
// What-If Workspace
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SimulateWhatIfBody {
    selector: UnifiedPortfolioSelector,
    actions: Vec<WhatIfAction>,
}

async fn simulate_what_if(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<SimulateWhatIfBody>,
) -> Result<Json<WhatIfSimulationResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "What-If portfolio simulation")?;
    let resp =
        wealth_service::simulate_what_if_actions(&state, &body.selector, &body.actions).await?;
    Ok(Json(resp))
}

async fn list_what_ifs(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<WhatIfScenarioRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "What-If scenarios")?;
    let list = state.store.list_what_ifs().await.map_err(map_store_error)?;
    Ok(Json(list))
}

async fn get_what_if(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<WhatIfScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "What-If scenarios")?;
    let rec = state
        .store
        .get_what_if(&id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("What-If scenario '{id}' not found.")))?;
    Ok(Json(rec))
}

async fn save_what_if(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut rec): AppJson<WhatIfScenarioRecord>,
) -> Result<Json<WhatIfScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving What-If scenarios")?;
    let now = Utc::now();
    rec.updated_at = now;
    let id = state
        .store
        .save_what_if(&rec)
        .await
        .map_err(map_store_error)?;
    rec.id = id.clone();
    state
        .audit("what_if.save", "what_if", Some(id), Some(&ctx))
        .await;
    Ok(Json(rec))
}

async fn delete_what_if(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting What-If scenarios")?;
    state
        .store
        .delete_what_if(&id)
        .await
        .map_err(map_store_error)?;
    state
        .audit("what_if.delete", "what_if", Some(id.clone()), Some(&ctx))
        .await;
    Ok(Json(json!({ "deleted": id })))
}

// ============================================================================
// Sync / Reconciliation & Household Report
// ============================================================================

async fn reconcile_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ReconcileRequestInput>,
) -> Result<Json<ReconciliationReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio reconciliation")?;
    let report = wealth_service::run_portfolio_reconciliation(&state, &body, Some(&ctx)).await?;
    Ok(Json(report))
}

async fn preview_household_migration_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<HouseholdMigrationReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Household migration preview")?;
    let report = wealth_service::preview_household_migration(&state).await?;
    Ok(Json(report))
}

async fn apply_household_migration_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<HouseholdMigrationReport>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Household migration apply")?;
    let report = wealth_service::apply_household_migration(&state, Some(&ctx)).await?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevertMigrationBody {
    backup_id: String,
}

async fn revert_household_migration_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<RevertMigrationBody>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Household migration revert")?;
    let res =
        wealth_service::revert_household_migration(&state, &body.backup_id, Some(&ctx)).await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HouseholdReportBody {
    #[serde(flatten)]
    selector: UnifiedPortfolioSelector,
    #[serde(default = "default_true_flag")]
    include_risk: bool,
    #[serde(default = "default_true_flag")]
    include_stress: bool,
}

fn default_true_flag() -> bool {
    true
}

async fn household_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<HouseholdReportBody>,
) -> Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Household investment reporting")?;
    let report = wealth_service::generate_household_report(
        &state,
        &body.selector,
        body.include_risk,
        body.include_stress,
    )
    .await?;
    Ok(Json(report))
}
