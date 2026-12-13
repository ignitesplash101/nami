//! Admin-only HTTP routes for Phase 73 Interactive Portfolio Analysis (`/api/analysis/*`).
//!
//! Strictly admin-gated, user-scoped, and feature-flagged via `INTERACTIVE_ANALYSIS_ENABLED`.

use axum::extract::{Extension, Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use http::HeaderMap;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{json, Value};

use nami_core::analysis::{
    AnalysisChartSpec, AnalysisChartType, AnalysisComparisonResponse, AnalysisOperationKind,
    AnalysisRunRecord, AnalysisThreadRecord, AskAnalysisResponse, ANALYSIS_CATALOG_VERSION,
};
use nami_core::wealth::UnifiedPortfolioSelector;
use nami_llm::{
    build_redacted_review_context, estimate_review_cost, execute_gemini_assumption_review,
    run_deterministic_diagnostics, ExecuteReviewRequest,
};

use crate::analysis_service::{
    ask_analysis, branch_from_heatmap_cell, branch_stress_run, build_chart_spec_for_run,
    compare_analysis_runs_impl, create_analysis_run, execute_review_and_rerun,
    generate_sensitivity_heatmap_run, get_cached_analysis_run, load_thread_runs,
    refresh_analysis_run, replay_analysis_run, AskAnalysisInput, BranchCellOutcome,
    CreateAnalysisRunInput, DEFAULT_ANALYSIS_OWNER,
};
use crate::context::RequestContext;
use crate::errors::{map_run_error, map_store_error, ApiError, AppJson};
use crate::routes::extract_context;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/analysis", get(list_analyses))
        .route("/api/analysis/runs", post(create_run_handler))
        .route(
            "/api/analysis/threads/{analysis_id}",
            get(get_thread_handler).delete(delete_thread_handler),
        )
        .route(
            "/api/analysis/runs/{run_id}",
            get(get_run_handler).delete(delete_run_handler),
        )
        .route("/api/analysis/ask", post(ask_analysis_handler))
        .route("/api/analysis/visualize", post(visualize_analysis_handler))
        .route("/api/analysis/review", post(review_analysis_handler))
        .route("/api/analysis/rerun", post(rerun_analysis_handler))
        .route("/api/analysis/compare", post(compare_analyses_handler))
}

fn require_enabled_and_admin(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    action: &str,
) -> std::result::Result<(), ApiError> {
    state.require_admin(headers, Some(ctx), action)?;
    if !state.config.interactive_analysis_enabled {
        return Err(ApiError::not_found(
            "Interactive portfolio analysis is disabled on this deployment.",
        ));
    }
    Ok(())
}

async fn list_analyses(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Interactive analysis")?;
    let threads = state
        .store
        .list_analysis_threads(DEFAULT_ANALYSIS_OWNER)
        .await
        .map_err(map_store_error)?;
    let runs = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, None)
        .await
        .map_err(map_store_error)?;
    Ok(Json(json!({
        "catalog_version": ANALYSIS_CATALOG_VERSION,
        "threads": threads,
        "runs": runs,
    })))
}

async fn create_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<CreateAnalysisRunInput>,
) -> std::result::Result<Json<AnalysisRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Create analysis run")?;
    let run = create_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, body).await?;
    Ok(Json(run))
}

async fn get_thread_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(analysis_id): Path<String>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Read analysis thread")?;
    let thread: AnalysisThreadRecord = state
        .store
        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, &analysis_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Analysis thread '{analysis_id}' not found."))
        })?;
    let mut runs = if !thread.run_ids.is_empty() {
        load_thread_runs(&state, DEFAULT_ANALYSIS_OWNER, &thread.run_ids).await
    } else {
        state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
            .await
            .map_err(map_store_error)?
    };
    for r in &mut runs {
        let extra = state.get_run_reviews(&r.run_id);
        for rev in extra {
            if !r.reviews.iter().any(|x| x.review_id == rev.review_id) {
                r.reviews.push(rev);
            }
        }
    }
    Ok(Json(json!({
        "thread": thread,
        "runs": runs,
    })))
}

async fn delete_thread_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(analysis_id): Path<String>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Delete analysis thread")?;
    let runs = state
        .store
        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(&analysis_id))
        .await
        .map_err(map_store_error)?;
    for r in &runs {
        state
            .store
            .delete_analysis_run(DEFAULT_ANALYSIS_OWNER, &r.run_id)
            .await
            .map_err(map_store_error)?;
        state
            .analysis_review_cache
            .evict_run(DEFAULT_ANALYSIS_OWNER, &r.run_id);
    }
    state
        .store
        .delete_analysis_thread(DEFAULT_ANALYSIS_OWNER, &analysis_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(
        json!({ "deleted": analysis_id, "deleted_runs": runs.len() }),
    ))
}

async fn get_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(run_id): Path<String>,
) -> std::result::Result<Json<AnalysisRunRecord>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Read analysis run")?;
    let mut run = get_cached_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Analysis run '{run_id}' not found.")))?;
    for rev in state.get_run_reviews(&run.run_id) {
        if !run.reviews.iter().any(|x| x.review_id == rev.review_id) {
            run.reviews.push(rev);
        }
    }
    Ok(Json(run))
}

async fn delete_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(run_id): Path<String>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Delete analysis run")?;
    state
        .store
        .delete_analysis_run(DEFAULT_ANALYSIS_OWNER, &run_id)
        .await
        .map_err(map_store_error)?;
    state
        .analysis_review_cache
        .evict_run(DEFAULT_ANALYSIS_OWNER, &run_id);
    Ok(Json(json!({ "deleted": run_id })))
}

async fn ask_analysis_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(mut body): AppJson<AskAnalysisInput>,
) -> std::result::Result<Json<AskAnalysisResponse>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Ask Nami")?;
    if body.client_surface.is_none() {
        body.client_surface = Some("web".to_string());
    }
    let resp = Box::pin(ask_analysis(&state, DEFAULT_ANALYSIS_OWNER, body)).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VisualizeBody {
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    analysis_id: Option<String>,
    #[serde(default)]
    chart_type: Option<AnalysisChartType>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    top_n: Option<usize>,
    #[serde(default)]
    group_by: Option<String>,
    #[serde(default)]
    selected_id: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    compare_run_ids: Vec<String>,
    #[serde(default)]
    selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    scenario_key: Option<String>,
}

async fn visualize_analysis_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<VisualizeBody>,
) -> std::result::Result<Json<AnalysisChartSpec>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Visualize analysis")?;
    let lang = body.language.as_deref().unwrap_or("en");
    let run = resolve_target_run(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        body.run_id.as_deref(),
        body.analysis_id.as_deref(),
        body.selector.clone(),
        body.scenario_key.clone(),
        body.reporting_currency.clone(),
        lang,
    )
    .await?;
    let compared = if body.compare_run_ids.is_empty() {
        Vec::new()
    } else {
        load_thread_runs(&state, DEFAULT_ANALYSIS_OWNER, &body.compare_run_ids).await
    };
    let ctype = body.chart_type.unwrap_or(AnalysisChartType::PnlWaterfall);
    let spec = build_chart_spec_for_run(
        &run,
        ctype,
        body.reporting_currency.as_deref(),
        body.top_n,
        body.group_by.as_deref(),
        body.selected_id.as_deref(),
        lang,
        &compared,
    );
    Ok(Json(spec))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewBody {
    run_id: String,
    #[serde(default = "default_review_mode")]
    mode: String,
    #[serde(default)]
    focus_note: Option<String>,
    #[serde(default)]
    locked_factors: Vec<String>,
    #[serde(default)]
    allow_search: bool,
    #[serde(default)]
    max_approved_cost_usd: Option<f64>,
}

fn default_review_mode() -> String {
    "estimate".to_string()
}

async fn review_analysis_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ReviewBody>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Review analysis assumptions")?;
    let run = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &body.run_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Analysis run '{}' not found.", body.run_id)))?;
    let diags = run_deterministic_diagnostics(&run);
    let rctx = build_redacted_review_context(&run, body.focus_note.as_deref(), &diags);
    let quote = estimate_review_cost(
        state.store.as_ref(),
        &state.config,
        &rctx,
        body.allow_search,
    )
    .await;
    match body.mode.trim().to_ascii_lowercase().as_str() {
        "deterministic" | "local" | "estimate" | "quote" => Ok(Json(json!({
            "mode": body.mode,
            "run_id": run.run_id,
            "deterministic_diagnostics": diags,
            "cost_quote": quote,
        }))),
        "gemini" => {
            state.check_llm_limit(&ctx)?;
            let rev = execute_gemini_assumption_review(ExecuteReviewRequest {
                run: &run,
                focus_note: body.focus_note.as_deref(),
                extra_locked_factors: &body.locked_factors,
                allow_search: body.allow_search,
                max_approved_cost_usd: body.max_approved_cost_usd,
                review_cache: &state.analysis_review_cache,
                store: state.store.clone(),
                transport: state.gemini_transport.clone(),
                config: &state.config,
            })
            .await
            .map_err(map_run_error)?;
            state.remember_run_review(&run.run_id, rev.clone());
            Ok(Json(json!({
                "mode": "gemini",
                "run_id": run.run_id,
                "cost_quote": quote,
                "review": rev,
            })))
        }
        other => Err(ApiError::unprocessable(format!(
            "Unsupported review mode '{other}'. Valid modes: deterministic, estimate, gemini."
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RerunBody {
    run_id: String,
    mode: String,
    #[serde(default)]
    factor_overrides: IndexMap<String, f64>,
    #[serde(default)]
    factor_deltas: IndexMap<String, f64>,
    #[serde(default)]
    locked_factors: Vec<String>,
    #[serde(default)]
    complete_unspecified: bool,
    #[serde(default)]
    apply_latest_review_patch: bool,
    #[serde(default)]
    branch_label: Option<String>,
    #[serde(default)]
    x_factor: Option<String>,
    #[serde(default)]
    x_range_pct: Option<(f64, f64, f64)>,
    #[serde(default)]
    y_factor: Option<String>,
    #[serde(default)]
    y_range_pct: Option<(f64, f64, f64)>,
    #[serde(default)]
    row_idx: Option<usize>,
    #[serde(default)]
    col_idx: Option<usize>,
    #[serde(default)]
    scoped_unlock_factors: Vec<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    focus_note: Option<String>,
    #[serde(default)]
    allow_search: bool,
    #[serde(default)]
    max_approved_cost_usd: Option<f64>,
    #[serde(default)]
    language: Option<String>,
}

async fn rerun_analysis_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<RerunBody>,
) -> std::result::Result<Json<Value>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Rerun analysis")?;
    let lang = body.language.as_deref().unwrap_or("en");
    let parent = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &body.run_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Analysis run '{}' not found.", body.run_id)))?;

    match body.mode.trim().to_ascii_lowercase().as_str() {
        "replay" => {
            let (replayed, md) =
                replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &parent).await?;
            Ok(Json(json!({
                "operation_kind": "replay",
                "run": replayed,
                "summary_markdown": md,
                "actual_cost_usd": 0.0,
            })))
        }
        "branch" => {
            let mut overrides = body.factor_overrides;
            let mut locks = body.locked_factors;
            let mut lbl = body.branch_label.unwrap_or_else(|| "Branched Case".to_string());
            if body.apply_latest_review_patch && overrides.is_empty() {
                let latest = state
                    .get_run_reviews(&parent.run_id)
                    .into_iter()
                    .rev()
                    .find_map(|r| r.suggested_patch);
                if let Some(patch) = latest {
                    overrides = patch.factor_overrides;
                    locks = patch.preserved_locks;
                    lbl = format!("Reviewed ({})", patch.label);
                } else {
                    return Err(ApiError::bad_request(
                        "No validated Gemini alternative patch available on this run.",
                    ));
                }
            }
            let (child, diff) = branch_stress_run(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                &overrides,
                &body.factor_deltas,
                &locks,
                body.complete_unspecified,
                lbl,
                AnalysisOperationKind::Branch,
                lang,
            )
            .await?;
            let cmp = compare_analysis_runs_impl(&[parent, child.clone()], None, lang)?;
            Ok(Json(json!({
                "operation_kind": "branch",
                "run": child,
                "assumption_diff": diff,
                "comparison": cmp,
                "actual_cost_usd": 0.0,
            })))
        }
        "heatmap" => {
            let xf = body.x_factor.as_deref().unwrap_or("USDJPY");
            let xr = body.x_range_pct.unwrap_or((-10.0, 10.0, 5.0));
            let yf = body.y_factor.as_deref().unwrap_or("SPY");
            let yr = body.y_range_pct.unwrap_or((-20.0, 0.0, 5.0));
            let (child, chart) = generate_sensitivity_heatmap_run(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                xf,
                xr,
                yf,
                yr,
                lang,
            )
            .await?;
            Ok(Json(json!({
                "operation_kind": "branch",
                "run": child,
                "chart": chart,
                "actual_cost_usd": 0.0,
            })))
        }
        "review_and_rerun" => {
            state.check_llm_limit(&ctx)?;
            let (rev, child, cmp) = execute_review_and_rerun(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                body.focus_note.as_deref(),
                &body.locked_factors,
                body.allow_search,
                body.max_approved_cost_usd,
                lang,
            )
            .await?;
            state.remember_run_review(&parent.run_id, rev.clone());
            Ok(Json(json!({
                "operation_kind": "review_and_rerun",
                "actual_cost_usd": rev.actual_cost_usd,
                "review": rev,
                "run": child,
                "comparison": cmp,
            })))
        }
        "branch_from_cell" => {
            let (Some(ri), Some(ci)) = (body.row_idx, body.col_idx) else {
                return Err(ApiError::bad_request(
                    "branch_from_cell requires both row_idx and col_idx.",
                ));
            };
            match branch_from_heatmap_cell(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                ri,
                ci,
                &body.scoped_unlock_factors,
                body.request_id.as_deref(),
                lang,
            )
            .await?
            {
                BranchCellOutcome::Branched {
                    child,
                    diff,
                    idempotent_hit,
                } => {
                    let child = *child;
                    if let Ok(Some(mut th)) = state
                        .store
                        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, &child.analysis_id)
                        .await
                    {
                        if !th.run_ids.contains(&child.run_id) {
                            th.run_ids.push(child.run_id.clone());
                        }
                        th.active_run_id = child.run_id.clone();
                        th.active_chart_id = child.default_chart_id.clone();
                        let _ = state.store.save_analysis_thread(&th, None).await;
                    }
                    let cmp = compare_analysis_runs_impl(&[parent, child.clone()], None, lang)?;
                    Ok(Json(json!({
                        "operation_kind": "branch",
                        "idempotent_hit": idempotent_hit,
                        "run": child,
                        "assumption_diff": diff,
                        "comparison": cmp,
                        "actual_cost_usd": 0.0,
                    })))
                }
                BranchCellOutcome::LockedAxes { locked_axes, cell } => Ok(Json(json!({
                    "operation_kind": "explain_or_visualize",
                    "locked_axes_blocked": locked_axes,
                    "cell": cell,
                    "requires_scoped_unlock": true,
                    "actual_cost_usd": 0.0,
                }))),
            }
        }
        "refresh" => {
            let (refreshed, diff) =
                refresh_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &parent, lang).await?;
            Ok(Json(json!({
                "operation_kind": "refresh",
                "run": refreshed,
                "assumption_diff": diff,
                "actual_cost_usd": 0.0,
            })))
        }
        other => Err(ApiError::unprocessable(format!(
            "Unsupported rerun mode '{other}'. Valid modes: replay, branch, branch_from_cell, heatmap, review_and_rerun, refresh."
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareBody {
    #[serde(default)]
    run_ids: Vec<String>,
    #[serde(default)]
    analysis_id: Option<String>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

async fn compare_analyses_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<CompareBody>,
) -> std::result::Result<Json<AnalysisComparisonResponse>, ApiError> {
    let ctx = extract_context(ext);
    require_enabled_and_admin(&state, &headers, &ctx, "Compare analysis runs")?;
    let lang = body.language.as_deref().unwrap_or("en");
    let mut runs = Vec::new();
    if !body.run_ids.is_empty() {
        for rid in body.run_ids.iter().take(4) {
            if let Some(r) = state
                .store
                .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                .await
                .map_err(map_store_error)?
            {
                runs.push(r);
            }
        }
    } else if let Some(ref aid) = body.analysis_id {
        let mut all = state
            .store
            .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
            .await
            .map_err(map_store_error)?;
        all.reverse(); // chronological
        for r in all.into_iter().take(4) {
            runs.push(r);
        }
    }
    let cmp = compare_analysis_runs_impl(&runs, body.reporting_currency.as_deref(), lang)?;
    Ok(Json(cmp))
}

#[allow(clippy::too_many_arguments)]
async fn resolve_target_run(
    state: &AppState,
    owner_id: &str,
    run_id: Option<&str>,
    analysis_id: Option<&str>,
    selector: Option<UnifiedPortfolioSelector>,
    scenario_key: Option<String>,
    reporting_currency: Option<String>,
    lang: &str,
) -> std::result::Result<AnalysisRunRecord, ApiError> {
    if let Some(rid) = run_id {
        return get_cached_analysis_run(state, owner_id, rid)
            .await?
            .ok_or_else(|| ApiError::not_found(format!("Analysis run '{rid}' not found.")));
    }
    if let Some(aid) = analysis_id {
        let th = state
            .store
            .get_analysis_thread(owner_id, aid)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| ApiError::not_found(format!("Analysis thread '{aid}' not found.")))?;
        return get_cached_analysis_run(state, owner_id, &th.active_run_id)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!("Active run '{}' not found.", th.active_run_id))
            });
    }
    create_analysis_run(
        state,
        owner_id,
        CreateAnalysisRunInput {
            selector,
            scenario_key,
            reporting_currency,
            language: Some(lang.to_string()),
            as_of_date: Option::<NaiveDate>::None,
            ..Default::default()
        },
    )
    .await
}
