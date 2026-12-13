//! Authenticated MCP tools and workflow prompt for Admin-Only Predictive Stress Testing.
//!
//! 100% delegates to `crate::predictive_stress_service` so Web UI and MCP return identical
//! distributions, tail drivers, cost telemetry, and owner-scoped persistence.
//!
//! Safety invariants:
//! - Hidden from `tools/list` and blocked on direct `tools/call` whenever
//!   `config.predictive_stress_enabled == false`.
//! - Read-only tool `predictive_stress_read` NEVER triggers paid inference.
//! - Baseline (`run_predictive_stress_baseline`) and replay (`replay_predictive_stress`)
//!   NEVER trigger paid inference.
//! - Explicit paid refresh (`refresh_predictive_stress_scenarios`) requires `scenario:run`
//!   scope and enforces all budget, retry, concurrency, and validation guardrails.

use serde_json::{json, Map, Value};

use nami_core::predictive_stress::PREDICTIVE_STRESS_DISCLAIMER;
use nami_core::security::{SCOPE_ANALYTICS_RUN, SCOPE_PORTFOLIO_READ, SCOPE_SCENARIO_RUN};

use crate::context::RequestContext;
use crate::errors::ApiError;
use crate::oauth::McpCaller;
use crate::predictive_stress_service::{
    self, EstimateRefreshInput, RecordForecastOutcomeInput, RefreshScenariosInput,
    ReplayScenarioSetInput, RunBaselineInput, DEFAULT_ADMIN_OWNER_ID,
};
use crate::state::AppState;

/// MCP tool names owned by Predictive Stress Testing.
pub const PREDICTIVE_STRESS_TOOL_NAMES: &[&str] = &[
    "predictive_stress_read",
    "run_predictive_stress_baseline",
    "refresh_predictive_stress_scenarios",
    "replay_predictive_stress",
    "record_predictive_stress_outcome",
];

pub const PREDICTIVE_STRESS_LONG_TOOLS: &[&str] = &[
    "run_predictive_stress_baseline",
    "refresh_predictive_stress_scenarios",
    "replay_predictive_stress",
];

pub fn is_predictive_stress_tool(name: &str) -> bool {
    PREDICTIVE_STRESS_TOOL_NAMES.contains(&name)
}

pub fn required_scope_for_predictive_tool(tool_name: &str) -> &'static str {
    match tool_name {
        "predictive_stress_read" => SCOPE_PORTFOLIO_READ,
        "run_predictive_stress_baseline"
        | "replay_predictive_stress"
        | "record_predictive_stress_outcome" => SCOPE_ANALYTICS_RUN,
        "refresh_predictive_stress_scenarios" => SCOPE_SCENARIO_RUN,
        _ => SCOPE_SCENARIO_RUN,
    }
}

fn tool_annotations(
    title: &str,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
) -> Value {
    json!({
        "title": title,
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world,
    })
}

/// Resolve canonical owner ID from the authenticated MCP caller.
pub fn owner_id_for_mcp_caller(_caller: &McpCaller) -> &'static str {
    // Single-tenant admin owner scope shared cleanly between Admin Web UI and Admin MCP.
    DEFAULT_ADMIN_OWNER_ID
}

/// Tool definitions exposed ONLY when `config.predictive_stress_enabled == true`.
pub fn predictive_stress_tool_definitions(enabled: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    vec![
        json!({
            "name": "predictive_stress_read",
            "description": "STRICTLY READ-ONLY ($0 AI): inspect Predictive Stress status/budget, estimate refresh cost before dispatch, list or fetch saved scenario sets, saved simulation runs, exports (json/csv), job status, or walk-forward forecast validation stats. Never triggers paid model calls.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "status",
                            "estimate",
                            "list_scenario_sets",
                            "get_scenario_set",
                            "list_runs",
                            "repair_preview",
                            "get_run",
                            "export_run",
                            "get_job",
                            "list_forecasts"
                        ]
                    },
                    "id": { "type": "string", "description": "Scenario set ID, run ID, or job ID." },
                    "format": { "type": "string", "enum": ["json", "csv"], "default": "json" },
                    "limit": { "type": "integer", "default": 25 },
                    "theme_prompt": { "type": "string", "description": "Optional macro theme for action='estimate'." },
                    "enable_search": { "type": "boolean", "default": false },
                    "as_of_date": { "type": "string", "description": "Optional YYYY-MM-DD valuation date." }
                }
            },
            "annotations": tool_annotations("Read Predictive Stress State & Estimates (No AI)", true, false, true, false),
        }),
        json!({
            "name": "run_predictive_stress_baseline",
            "description": "Run a zero-AI 1-week Filtered Historical Simulation (FHS) Monte Carlo baseline across one or more books/groups with seeded paths (10,000 preview or 100,000 detailed) and optional non-destructive Before/After position edits. Zero AI charges.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selectors": { "type": "array", "items": { "type": "object" }, "description": "One or more UnifiedPortfolioSelectors revalued separately on shared paths." },
                    "selector": { "type": "object", "description": "Single UnifiedPortfolioSelector." },
                    "horizon_weeks": { "type": "number", "default": 1.0 },
                    "tier": { "type": "string", "enum": ["preview", "detailed"], "default": "preview" },
                    "num_paths": { "type": "integer" },
                    "seed": { "type": "integer", "default": 42 },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "threshold_losses_pct": { "type": "array", "items": { "type": "number" } },
                    "threshold_loss_reporting": { "type": "number" },
                    "hypothetical_edits": { "type": "array", "items": { "type": "object" } },
                    "hypothetical_label": { "type": "string" },
                    "allow_stale_data": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Run FHS Baseline Monte Carlo (No AI)", false, false, true, false),
        }),
        json!({
            "name": "refresh_predictive_stress_scenarios",
            "description": "EXPLICIT PAID ACTION (or zero-AI fallback when use_fallback_no_ai=true): generate and validate a coherent multi-scenario 1-week factor shock set from one shared macro market snapshot (zero holdings/PII sent to model). Enforces per-refresh ($0.20), monthly ($5.00), max attempts (3), and shared daily caps fail-closed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "horizon_weeks": { "type": "number", "default": 1.0 },
                    "theme_prompt": { "type": "string", "description": "Optional macro theme prompt. Omit to let AI autonomously select today's most likely 1-week cross-asset stress scenarios from the live market snapshot (default). Must NOT contain personal holdings or PII." },
                    "enable_search": { "type": "boolean", "default": false },
                    "use_fallback_no_ai": { "type": "boolean", "default": false },
                    "scenario_count_target": { "type": "integer", "default": 3 },
                    "as_of_date": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Refresh Predictive Stress Scenario Set", false, false, false, true),
        }),
        json!({
            "name": "replay_predictive_stress",
            "description": "ZERO-AI DETERMINISTIC REPLAY: replay a saved scenario set on the exact same seeded paths across any books, groups, or non-destructive hypothetical position edits. Optional user scenario_weights produce clearly labeled uncalibrated scenario-weighted stress results.",
            "inputSchema": {
                "type": "object",
                "required": ["scenario_set_id"],
                "properties": {
                    "scenario_set_id": { "type": "string" },
                    "selectors": { "type": "array", "items": { "type": "object" } },
                    "selector": { "type": "object" },
                    "selected_scenario_ids": { "type": "array", "items": { "type": "string" } },
                    "scenario_weights": { "type": "object", "additionalProperties": { "type": "number" } },
                    "tier": { "type": "string", "enum": ["preview", "detailed"], "default": "preview" },
                    "num_paths": { "type": "integer" },
                    "seed": { "type": "integer", "default": 42 },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "threshold_losses_pct": { "type": "array", "items": { "type": "number" } },
                    "threshold_loss_reporting": { "type": "number" },
                    "hypothetical_edits": { "type": "array", "items": { "type": "object" } },
                    "hypothetical_label": { "type": "string" },
                    "allow_stale_replay": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Replay Saved Stress Scenario Set (No AI)", false, false, true, false),
        }),
        json!({
            "name": "record_predictive_stress_outcome",
            "description": "Record a realized 1-week portfolio loss against a persisted forecast record for walk-forward VaR validation and breach-clustering tracking (zero AI calls).",
            "inputSchema": {
                "type": "object",
                "required": ["forecast_id", "realized_loss_pct"],
                "properties": {
                    "forecast_id": { "type": "string" },
                    "realized_loss_pct": { "type": "number" }
                }
            },
            "annotations": tool_annotations("Record Forecast Realized Outcome", false, false, false, false),
        }),
    ]
}

pub fn predictive_stress_prompt_definitions(enabled: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    vec![json!({
        "name": "predictive_stress_review",
        "title": "Predictive Stress & Tail Risk Review",
        "description": "Guided admin workflow: inspect budget estimate, run zero-AI FHS baseline, replay a saved coherent stress scenario set across books, and test a hypothetical position change on shared paths.",
        "arguments": [
            {
                "name": "portfolio_id",
                "description": "Optional saved portfolio or group ID.",
                "required": false
            }
        ]
    })]
}

pub fn get_predictive_stress_prompt(
    enabled: bool,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Value> {
    if !enabled || name != "predictive_stress_review" {
        return None;
    }
    let book = args
        .get("portfolio_id")
        .and_then(Value::as_str)
        .unwrap_or("the admin's default portfolio");
    Some(json!({
        "description": "Run a reproducible Predictive Stress Testing review without unnecessary AI spend.",
        "messages": [{
            "role": "user",
            "content": {
                "type": "text",
                "text": format!(
                    "1. Call `predictive_stress_read` with action='list_scenario_sets' and action='estimate' (strictly $0 AI).\n\
                     2. Call `run_predictive_stress_baseline` on {book} with seed=42.\n\
                     3. If a fresh saved scenario set exists, call `replay_predictive_stress` with seed=42 ($0 AI). Ask the user before calling `refresh_predictive_stress_scenarios` (paid action).\n\
                     4. Present baseline 95%/99% VaR & ES alongside clearly labeled conditional loss quantiles, worst-1% drivers (position, factor, currency, overlapping tags), representative tail path, and data quality notes. Never treat conditional stress or judgmental mixtures as calibrated predictive VaR."
                )
            }
        }]
    }))
}

fn tool_ok(summary: String, structured: Value) -> Value {
    json!({
        "content": [{ "type": "text", "text": summary }],
        "structuredContent": structured,
        "isError": false,
    })
}

fn tool_err(msg: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true,
    })
}

fn api_err_to_mcp(err: ApiError) -> Value {
    let code = err.code.unwrap_or("error");
    let detail = err
        .body
        .get("detail")
        .map(|v| {
            v.as_str()
                .map(ToString::to_string)
                .unwrap_or_else(|| v.to_string())
        })
        .unwrap_or_else(|| err.body.to_string());
    tool_err(format!("[{code} / HTTP {}] {detail}", err.status.as_u16()))
}

/// Dispatch any Predictive Stress MCP tool call through `predictive_stress_service`.
pub async fn dispatch_predictive_stress_tool(
    state: &AppState,
    caller: &McpCaller,
    name: &str,
    args: &Map<String, Value>,
    ctx: Option<&RequestContext>,
) -> Value {
    if let Err(err) = predictive_stress_service::require_feature_enabled(state) {
        return api_err_to_mcp(err);
    }
    let owner_id = owner_id_for_mcp_caller(caller);
    let args_val = Value::Object(args.clone());

    match name {
        "predictive_stress_read" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match action.as_str() {
                "status" => {
                    match predictive_stress_service::get_feature_status_and_budget(state, owner_id)
                        .await
                    {
                        Ok(v) => tool_ok("Predictive Stress status & budget.".to_string(), v),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "estimate" => {
                    let parsed_as_of = match args.get("as_of_date") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) if s.trim().is_empty() => None,
                        Some(Value::String(s)) => {
                            match chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
                                Ok(d) => Some(d),
                                Err(_) => {
                                    return tool_err(
                                        "Invalid 'as_of_date': expected YYYY-MM-DD.".to_string(),
                                    );
                                }
                            }
                        }
                        Some(_) => {
                            return tool_err(
                                "Invalid 'as_of_date': expected YYYY-MM-DD string.".to_string(),
                            );
                        }
                    };
                    let est_in = EstimateRefreshInput {
                        horizon_weeks: 1.0,
                        theme_prompt: args
                            .get("theme_prompt")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        enable_search: args
                            .get("enable_search")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        scenario_count_target: 3,
                        as_of_date: parsed_as_of,
                    };
                    match predictive_stress_service::estimate_refresh(state, owner_id, &est_in)
                        .await
                    {
                        Ok(est) => tool_ok(
                            format!(
                                "Estimated refresh cost: ${:.4}/attempt (worst-case ${:.4}, cap ${:.2}, monthly remaining ${:.2}, can_dispatch={}).",
                                est.estimated_cost_per_attempt_usd,
                                est.worst_case_refresh_cost_usd,
                                est.per_refresh_cap_usd,
                                est.monthly_remaining_usd,
                                est.can_dispatch
                            ),
                            serde_json::to_value(est).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "list_scenario_sets" => {
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
                    match predictive_stress_service::list_scenario_sets(state, owner_id, limit)
                        .await
                    {
                        Ok(list) => tool_ok(
                            format!("Found {} saved predictive scenario set(s).", list.len()),
                            json!({ "scenario_sets": list, "disclaimer": PREDICTIVE_STRESS_DISCLAIMER }),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "get_scenario_set" => {
                    let Some(id) = args.get("id").and_then(Value::as_str) else {
                        return tool_err(
                            "Missing required 'id' for action='get_scenario_set'.".to_string(),
                        );
                    };
                    match predictive_stress_service::get_scenario_set(state, owner_id, id).await {
                        Ok(rec) => tool_ok(
                            format!(
                                "Scenario set '{}' ({} scenarios, source={:?}).",
                                rec.id,
                                rec.scenarios.len(),
                                rec.source
                            ),
                            serde_json::to_value(rec).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "list_runs" => {
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
                    match predictive_stress_service::list_runs_with_diagnostics(
                        state, owner_id, limit,
                    )
                    .await
                    {
                        Ok(report) => {
                            let summary = if report.damaged_count > 0
                                || report.degraded_seed_count > 0
                            {
                                format!(
                                    "Found {} readable predictive stress run(s) ({} with unrecoverable legacy float seed where exact path replay is unavailable; {} structurally damaged document(s) isolated without blocking history).",
                                    report.runs.len(),
                                    report.degraded_seed_count,
                                    report.damaged_count
                                )
                            } else {
                                format!(
                                    "Found {} saved predictive stress run(s).",
                                    report.runs.len()
                                )
                            };
                            tool_ok(summary, serde_json::to_value(report).unwrap_or(Value::Null))
                        }
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "repair_preview" => {
                    match predictive_stress_service::repair_runs(state, owner_id, true, None).await
                    {
                        Ok(report) => tool_ok(
                            format!(
                                "Dry-run repair scan: {} scanned, {} already v2, {} lossless upgrades available, {} unrecoverable float seeds to flag, {} malformed.",
                                report.scanned,
                                report.already_v2,
                                report.upgraded_lossless,
                                report.flagged_unrecoverable,
                                report.malformed_unrepairable
                            ),
                            serde_json::to_value(report).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "get_run" => {
                    let Some(id) = args.get("id").and_then(Value::as_str) else {
                        return tool_err("Missing required 'id' for action='get_run'.".to_string());
                    };
                    match predictive_stress_service::get_run(state, owner_id, id).await {
                        Ok(run) => tool_ok(
                            format!(
                                "Loaded run '{}' ({} book(s), seed={}).",
                                run.id,
                                run.books.len(),
                                run.seed
                            ),
                            serde_json::to_value(run).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "export_run" => {
                    let Some(id) = args.get("id").and_then(Value::as_str) else {
                        return tool_err(
                            "Missing required 'id' for action='export_run'.".to_string(),
                        );
                    };
                    let fmt = args
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("json")
                        .to_ascii_lowercase();
                    if fmt == "csv" {
                        match predictive_stress_service::export_run_csv(state, owner_id, id).await {
                            Ok(csv) => tool_ok(
                                format!("Exported run '{id}' as CSV ({} bytes).", csv.len()),
                                json!({ "format": "csv", "run_id": id, "csv": csv }),
                            ),
                            Err(e) => api_err_to_mcp(e),
                        }
                    } else {
                        match predictive_stress_service::get_run(state, owner_id, id).await {
                            Ok(run) => tool_ok(
                                format!("Exported run '{id}' as JSON."),
                                serde_json::to_value(run).unwrap_or(Value::Null),
                            ),
                            Err(e) => api_err_to_mcp(e),
                        }
                    }
                }
                "get_job" => {
                    let Some(id) = args.get("id").and_then(Value::as_str) else {
                        return tool_err("Missing required 'id' for action='get_job'.".to_string());
                    };
                    match predictive_stress_service::get_job_status(state, owner_id, id) {
                        Ok(job) => tool_ok(
                            format!("Job '{}' state={:?}.", job.job_id, job.state),
                            serde_json::to_value(job).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                "list_forecasts" => {
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
                    match predictive_stress_service::list_forecasts_and_validation(
                        state, owner_id, limit,
                    )
                    .await
                    {
                        Ok(out) => tool_ok(
                            format!(
                                "Forecast validation: {}/{} evaluated, gate_passed={}.",
                                out.summary.evaluated_sample_size,
                                out.summary.min_required_samples,
                                out.summary.calibration_gate_passed
                            ),
                            serde_json::to_value(out).unwrap_or(Value::Null),
                        ),
                        Err(e) => api_err_to_mcp(e),
                    }
                }
                other => tool_err(format!("Unknown predictive_stress_read action '{other}'.")),
            }
        }
        "run_predictive_stress_baseline" => {
            if let Some(c) = ctx {
                if let Err(err) = state.check_llm_limit(c) {
                    return api_err_to_mcp(err);
                }
            }
            let input: RunBaselineInput = match serde_json::from_value(args_val) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid baseline arguments: {e}")),
            };
            match predictive_stress_service::run_baseline(state, owner_id, &input, ctx).await {
                Ok(run) => tool_ok(
                    format!(
                        "Completed zero-AI FHS baseline run '{}' across {} book(s) ({} paths, seed={}, {}ms).",
                        run.id,
                        run.books.len(),
                        run.settings.num_paths,
                        run.seed,
                        run.runtime_ms
                    ),
                    serde_json::to_value(run).unwrap_or(Value::Null),
                ),
                Err(e) => api_err_to_mcp(e),
            }
        }
        "refresh_predictive_stress_scenarios" => {
            if let Some(c) = ctx {
                if let Err(err) = state.check_llm_limit(c) {
                    return api_err_to_mcp(err);
                }
            }
            let input: RefreshScenariosInput = match serde_json::from_value(args_val) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid refresh arguments: {e}")),
            };
            match predictive_stress_service::refresh_scenario_set(state, owner_id, &input, ctx)
                .await
            {
                Ok((rec, job)) => tool_ok(
                    format!(
                        "Saved scenario set '{}' ({} coherent scenarios, paid_calls={}, spend=${:.4}, remaining monthly=${:.2}).",
                        rec.id,
                        rec.scenarios.len(),
                        rec.cost_telemetry.paid_calls,
                        rec.cost_telemetry.estimated_spend_usd,
                        rec.cost_telemetry.remaining_monthly_budget_usd
                    ),
                    json!({ "scenario_set": rec, "job": job }),
                ),
                Err(e) => api_err_to_mcp(e),
            }
        }
        "replay_predictive_stress" => {
            if let Some(c) = ctx {
                if let Err(err) = state.check_llm_limit(c) {
                    return api_err_to_mcp(err);
                }
            }
            let input: ReplayScenarioSetInput = match serde_json::from_value(args_val) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid replay arguments: {e}")),
            };
            match predictive_stress_service::replay_scenario_set(state, owner_id, &input, ctx).await
            {
                Ok(run) => tool_ok(
                    format!(
                        "Replayed scenario set '{}' with 0 AI calls across {} book(s) ({} paths, seed={}, {}ms).",
                        input.scenario_set_id,
                        run.books.len(),
                        run.settings.num_paths,
                        run.seed,
                        run.runtime_ms
                    ),
                    serde_json::to_value(run).unwrap_or(Value::Null),
                ),
                Err(e) => api_err_to_mcp(e),
            }
        }
        "record_predictive_stress_outcome" => {
            let input: RecordForecastOutcomeInput = match serde_json::from_value(args_val) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid outcome arguments: {e}")),
            };
            match predictive_stress_service::record_forecast_outcome(state, owner_id, &input, ctx)
                .await
            {
                Ok(out) => tool_ok(
                    format!(
                        "Recorded outcome for '{}'. Evaluated samples: {}.",
                        input.forecast_id, out.summary.evaluated_sample_size
                    ),
                    serde_json::to_value(out).unwrap_or(Value::Null),
                ),
                Err(e) => api_err_to_mcp(e),
            }
        }
        other => tool_err(format!("Unknown predictive stress tool '{other}'.")),
    }
}
