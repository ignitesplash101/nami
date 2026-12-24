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
    AnalysisRunRecord, AskAnalysisResponse, ComparisonThresholdRule, PositionSizingRequest,
    ThresholdRuleMutation, ANALYSIS_CATALOG_VERSION,
};
use nami_core::wealth::UnifiedPortfolioSelector;
use nami_llm::{
    build_redacted_review_context, estimate_review_cost, execute_gemini_assumption_review,
    merge_review_locks, run_deterministic_diagnostics, ExecuteReviewRequest,
};

use crate::analysis_nl::default_heatmap_range;
use crate::analysis_service::{
    add_named_baseline, ask_analysis, branch_from_heatmap_cell, branch_stress_run_with_request_id,
    build_chart_spec_for_run_with_baseline, compare_analysis_runs_impl, complete_matrix_cell_run,
    create_analysis_run, execute_multi_market_size_test, execute_review_and_rerun,
    generate_sensitivity_heatmap_run, get_cached_analysis_run, load_reconciled_thread_with_runs,
    mutate_thread_atomic, refresh_analysis_run, replay_analysis_run, resolve_comparison_view,
    upsert_thread_comparison, AskAnalysisInput, BranchCellOutcome, CreateAnalysisRunInput,
    MultiMarketSizeTestInput, ResolveComparisonInput, DEFAULT_ANALYSIS_OWNER,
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
    let (thread, runs) =
        load_reconciled_thread_with_runs(&state, DEFAULT_ANALYSIS_OWNER, &analysis_id).await?;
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
    let run = get_cached_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &run_id).await?;
    state
        .store
        .delete_analysis_run(DEFAULT_ANALYSIS_OWNER, &run_id)
        .await
        .map_err(map_store_error)?;
    state
        .analysis_review_cache
        .evict_run(DEFAULT_ANALYSIS_OWNER, &run_id);
    if let Some(run) = run {
        // Saved comparisons keep the ID on purpose: reopening one reports the missing case.
        mutate_thread_atomic(&state, DEFAULT_ANALYSIS_OWNER, &run.analysis_id, |th| {
            th.run_ids.retain(|id| *id != run_id);
            if th.active_run_id == run_id {
                th.active_run_id = run
                    .parent_run_id
                    .clone()
                    .filter(|id| th.run_ids.contains(id))
                    .or_else(|| th.run_ids.last().cloned())
                    .unwrap_or_default();
                th.active_chart_id = None;
            }
        })
        .await?;
    }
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
    if body.allow_paid_review {
        state.check_llm_limit(&ctx)?;
    }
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
    comparison_id: Option<String>,
    #[serde(default)]
    baseline_run_id: Option<String>,
    #[serde(default)]
    target_run_id: Option<String>,
    #[serde(default)]
    reference_run_id: Option<String>,
    #[serde(default)]
    chart_type: Option<AnalysisChartType>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    top_n: Option<usize>,
    #[serde(default)]
    ranking_mode: Option<String>,
    #[serde(default)]
    group_by: Option<String>,
    #[serde(default)]
    factor_method: Option<String>,
    #[serde(default)]
    expand_other: Option<bool>,
    #[serde(default)]
    swap: bool,
    #[serde(default)]
    selected_id: Option<String>,
    #[serde(default)]
    comparison_mode: Option<String>,
    #[serde(default)]
    sort_metric: Option<String>,
    #[serde(default)]
    threshold_rules: Option<Vec<ComparisonThresholdRule>>,
    #[serde(default)]
    threshold_mutation: Option<ThresholdRuleMutation>,
    #[serde(default)]
    sizing_request: Option<PositionSizingRequest>,
    #[serde(default)]
    expected_settings_version: Option<u64>,
    #[serde(default)]
    client_tab_id: Option<String>,
    #[serde(default)]
    preview_id: Option<String>,
    #[serde(default)]
    is_preview: bool,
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
    if body.comparison_id.is_some()
        || (body.baseline_run_id.is_some() && body.target_run_id.is_some())
    {
        let prefer_factors = body.group_by.as_deref() == Some("factor");
        let cmp = resolve_comparison_view(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            ResolveComparisonInput {
                comparison_id: body.comparison_id,
                analysis_id: body.analysis_id,
                run_ids: body.compare_run_ids,
                baseline_run_id: body.baseline_run_id,
                target_run_id: body.target_run_id,
                reference_run_id: body.reference_run_id,
                reporting_currency: body.reporting_currency,
                top_n: body.top_n,
                ranking_mode: body.ranking_mode,
                group_by: body.group_by,
                factor_method: body.factor_method,
                expand_other: body.expand_other,
                swap: body.swap,
                selected_mark_id: body.selected_id,
                comparison_mode: body.comparison_mode,
                sort_metric: body.sort_metric,
                asks_why_interaction: false,
                threshold_rules: body.threshold_rules,
                threshold_mutation: body.threshold_mutation,
                sizing_request: body.sizing_request,
                expected_settings_version: body.expected_settings_version,
                client_tab_id: body.client_tab_id,
                preview_id: body.preview_id,
                is_preview: body.is_preview,
                language: body.language,
                persist: false,
            },
        )
        .await?;
        let spec = if prefer_factors {
            cmp.factors_chart
                .or(cmp.holdings_chart)
                .unwrap_or(cmp.chart)
        } else {
            cmp.holdings_chart
                .or(cmp.factors_chart)
                .unwrap_or(cmp.chart)
        };
        return Ok(Json(spec));
    }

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
    let mut compared = Vec::new();
    let mut missing_ids = Vec::new();
    for id in &body.compare_run_ids {
        match get_cached_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, id).await? {
            Some(r) => compared.push(r),
            None => missing_ids.push(id.as_str()),
        }
    }
    add_named_baseline(
        &state,
        body.baseline_run_id.as_deref(),
        &run,
        &mut compared,
        lang,
    )
    .await?;
    let ctype = body.chart_type.unwrap_or(AnalysisChartType::PnlWaterfall);
    let mut spec = build_chart_spec_for_run_with_baseline(
        &run,
        ctype,
        body.reporting_currency.as_deref(),
        body.top_n,
        body.group_by.as_deref(),
        body.selected_id.as_deref(),
        body.baseline_run_id.as_deref(),
        lang,
        &compared,
    );
    if !missing_ids.is_empty() {
        spec.warnings.push(if lang == "ja" {
            format!(
                "指定されたケースが見つからないため、比較に含めていません（削除済みまたは期限切れ）: {}。",
                missing_ids.join(", ")
            )
        } else {
            format!(
                "Requested cases were not found or have expired, so they are not in this comparison: {}.",
                missing_ids.join(", ")
            )
        });
    }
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
    #[serde(default)]
    comparison_id: Option<String>,
    #[serde(default)]
    language: Option<String>,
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
    let merged_locks = merge_review_locks(&run.locked_factors, &body.locked_factors);
    let mut rctx = build_redacted_review_context(&run, body.focus_note.as_deref(), &diags);
    rctx.locked_factors = merged_locks.clone();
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
            "selected_run_label": run.branch_label,
            "comparison_id": body.comparison_id,
            "preserved_locks": merged_locks,
            "cutoff_pricing_date": run.effective_pricing_date,
            "cutoff_factor_date": run.effective_factor_date,
            "language": body.language.as_deref().unwrap_or("en"),
            "redacted_scope": "factor_shocks_and_market_stats_only",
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
                "selected_run_label": run.branch_label,
                "preserved_locks": merged_locks,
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
    #[serde(default)]
    run_id: String,
    mode: String,
    #[serde(default)]
    portfolio_source_run_id: Option<String>,
    #[serde(default)]
    comparison_id: Option<String>,
    #[serde(default)]
    preview_id: Option<String>,
    #[serde(default)]
    preview_digest: Option<String>,
    #[serde(default)]
    expected_settings_version: Option<u64>,
    #[serde(default)]
    parent_run_ids: Vec<String>,
    #[serde(default)]
    proposed_weights: IndexMap<String, f64>,
    #[serde(default)]
    size_label: Option<String>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    factor_overrides: IndexMap<String, f64>,
    #[serde(default)]
    factor_deltas: IndexMap<String, f64>,
    #[serde(default)]
    locked_factors: Vec<String>,
    /// Omitted keeps the parent run's completion setting.
    #[serde(default)]
    complete_unspecified: Option<bool>,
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
    let mode_norm = body.mode.trim().to_ascii_lowercase();
    if mode_norm == "test_size_across_markets" {
        let mut proposed_upper = indexmap::IndexMap::new();
        for (k, v) in body.proposed_weights {
            proposed_upper.insert(k.trim().to_ascii_uppercase(), v);
        }
        let outcome = execute_multi_market_size_test(
            &state,
            DEFAULT_ANALYSIS_OWNER,
            MultiMarketSizeTestInput {
                comparison_id: body.comparison_id,
                preview_id: body.preview_id,
                preview_digest: body.preview_digest,
                expected_settings_version: body.expected_settings_version,
                parent_run_ids: body.parent_run_ids,
                proposed_weights: proposed_upper,
                size_label: body.size_label.unwrap_or_default(),
                request_id: body.request_id,
                reporting_currency: body.reporting_currency,
                lang: lang.to_string(),
            },
        )
        .await?;
        return Ok(Json(json!({
            "operation_kind": "branch",
            "original_comparison_id": outcome.original_comparison_id,
            "preview_id": outcome.preview_id,
            "preview_digest": outcome.preview_digest,
            "new_comparison": outcome.new_comparison,
            "created_runs": outcome.created_runs,
            "predicted_vs_actual": outcome.predicted_vs_actual,
            "verification_status": outcome.verification_status,
            "verification_summary": outcome.verification_summary,
            "idempotent_hits": outcome.idempotent_hits,
            "partial_failures": outcome.partial_failures,
            "summary_markdown": outcome.summary_markdown,
            "actual_cost_usd": 0.0,
        })));
    }
    let parent = state
        .store
        .get_analysis_run(DEFAULT_ANALYSIS_OWNER, &body.run_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Analysis run '{}' not found.", body.run_id)))?;

    match mode_norm.as_str() {
        "replay" => {
            let (replayed, md, verification) =
                replay_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, &parent).await?;
            Ok(Json(json!({
                "operation_kind": "replay",
                "run": replayed,
                "replay_verification": verification,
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
            let (child, diff) = branch_stress_run_with_request_id(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                &overrides,
                &body.factor_deltas,
                &locks,
                body.complete_unspecified
                    .unwrap_or(parent.completion_enabled.unwrap_or(false)),
                lbl,
                AnalysisOperationKind::Branch,
                lang,
                body.request_id.as_deref(),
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
            let xr = body
                .x_range_pct
                .unwrap_or_else(|| default_heatmap_range(xf));
            let yf = body.y_factor.as_deref().unwrap_or("SPY");
            let yr = body
                .y_range_pct
                .unwrap_or_else(|| default_heatmap_range(yf));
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
            let eff_ccy = body
                .reporting_currency
                .as_deref()
                .or(Some(parent.reporting_currency.as_str()));
            let (rev, child, cmp) = execute_review_and_rerun(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                body.focus_note.as_deref(),
                &body.locked_factors,
                body.allow_search,
                body.max_approved_cost_usd,
                eff_ccy,
                lang,
            )
            .await?;
            state.remember_run_review(&parent.run_id, rev.clone());
            if let Some(ref ch) = child {
                if let Some(ref c) = cmp {
                    if let Some(ref pv) = c.persisted_view {
                        let pv_clone = pv.clone();
                        let _ = mutate_thread_atomic(
                            &state,
                            DEFAULT_ANALYSIS_OWNER,
                            &ch.analysis_id,
                            |th| {
                                upsert_thread_comparison(th, pv_clone.clone());
                            },
                        )
                        .await?;
                    }
                }
            }
            Ok(Json(json!({
                "operation_kind": "review_and_rerun",
                "actual_cost_usd": rev.actual_cost_usd,
                "review": rev,
                "run": child,
                "comparison": cmp,
            })))
        }
        "complete_matrix_cell" => {
            let port_id = body.portfolio_source_run_id.as_deref().ok_or_else(|| {
                ApiError::bad_request(
                    "complete_matrix_cell requires 'portfolio_source_run_id' alongside shock parent 'run_id'.",
                )
            })?;
            let port_source = get_cached_analysis_run(&state, DEFAULT_ANALYSIS_OWNER, port_id)
                .await?
                .ok_or_else(|| {
                    ApiError::not_found(format!(
                        "Portfolio source run '{port_id}' not found."
                    ))
                })?;
            let outcome = complete_matrix_cell_run(
                &state,
                DEFAULT_ANALYSIS_OWNER,
                &parent,
                &port_source,
                body.request_id.as_deref(),
                body.branch_label.clone(),
                lang,
            )
            .await?;
            let child = *outcome.child;
            let cmp = compare_analysis_runs_impl(
                &[parent, child.clone()],
                body.reporting_currency.as_deref(),
                lang,
            )?;
            Ok(Json(json!({
                "operation_kind": "branch",
                "idempotent_hit": outcome.idempotent_hit,
                "run": child,
                "assumption_diff": outcome.diff,
                "comparison": cmp,
                "actual_cost_usd": 0.0,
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
            "Unsupported rerun mode '{other}'. Valid modes: replay, branch, branch_from_cell, complete_matrix_cell, test_size_across_markets, heatmap, review_and_rerun, refresh."
        ))),
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareBody {
    #[serde(default)]
    run_ids: Vec<String>,
    #[serde(default)]
    baseline_run_id: Option<String>,
    #[serde(default)]
    target_run_id: Option<String>,
    #[serde(default)]
    reference_run_id: Option<String>,
    #[serde(default)]
    comparison_id: Option<String>,
    #[serde(default)]
    analysis_id: Option<String>,
    #[serde(default)]
    reporting_currency: Option<String>,
    #[serde(default)]
    top_n: Option<usize>,
    #[serde(default)]
    ranking_mode: Option<String>,
    #[serde(default)]
    group_by: Option<String>,
    #[serde(default)]
    factor_method: Option<String>,
    #[serde(default)]
    expand_other: Option<bool>,
    #[serde(default)]
    swap: bool,
    #[serde(default)]
    selected_mark_id: Option<String>,
    #[serde(default = "default_true")]
    persist: bool,
    #[serde(default)]
    comparison_mode: Option<String>,
    #[serde(default)]
    sort_metric: Option<String>,
    #[serde(default)]
    asks_why_interaction: bool,
    #[serde(default)]
    threshold_rules: Option<Vec<ComparisonThresholdRule>>,
    #[serde(default)]
    threshold_mutation: Option<ThresholdRuleMutation>,
    #[serde(default)]
    sizing_request: Option<PositionSizingRequest>,
    #[serde(default)]
    expected_settings_version: Option<u64>,
    #[serde(default)]
    client_tab_id: Option<String>,
    #[serde(default)]
    preview_id: Option<String>,
    #[serde(default)]
    is_preview: bool,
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
    let cmp = resolve_comparison_view(
        &state,
        DEFAULT_ANALYSIS_OWNER,
        ResolveComparisonInput {
            comparison_id: body.comparison_id,
            analysis_id: body.analysis_id,
            run_ids: body.run_ids,
            baseline_run_id: body.baseline_run_id,
            target_run_id: body.target_run_id,
            reference_run_id: body.reference_run_id,
            reporting_currency: body.reporting_currency,
            top_n: body.top_n,
            ranking_mode: body.ranking_mode,
            group_by: body.group_by,
            factor_method: body.factor_method,
            expand_other: body.expand_other,
            swap: body.swap,
            selected_mark_id: body.selected_mark_id,
            comparison_mode: body.comparison_mode,
            sort_metric: body.sort_metric,
            asks_why_interaction: body.asks_why_interaction,
            threshold_rules: body.threshold_rules,
            threshold_mutation: body.threshold_mutation,
            sizing_request: body.sizing_request,
            expected_settings_version: body.expected_settings_version,
            client_tab_id: body.client_tab_id,
            preview_id: body.preview_id,
            is_preview: body.is_preview,
            language: body.language,
            persist: body.persist,
        },
    )
    .await?;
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
