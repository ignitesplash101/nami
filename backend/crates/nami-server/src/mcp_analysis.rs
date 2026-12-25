//! Phase 73: Cohesive Interactive Portfolio Analysis MCP tools (`ask_analysis`,
//! `visualize_analysis`, `review_analysis`, `rerun_analysis`, `get_analysis`,
//! `compare_analyses`) + Official MCP Apps UI resource
//! (`ui://nami/analysis-chart.html`, `mimeType: "text/html;profile=mcp-app"`).
//!
//! Strictly gated behind `INTERACTIVE_ANALYSIS_ENABLED`, admin-only, narrow OAuth scopes.

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde_json::{json, Value};

use nami_core::analysis::{
    AnalysisChartSpec, AnalysisChartType, AnalysisComparisonResponse, AnalysisOperationKind,
    ComparisonThresholdRule, PositionSizingRequest, SelectionContext, ThresholdRuleMutation,
    ANALYSIS_CATALOG_VERSION, ANALYSIS_WIDGET_RESOURCE_VERSION,
};
use nami_core::portfolio::{get_sample_portfolio, Portfolio};
use nami_core::security::{SCOPE_ANALYTICS_RUN, SCOPE_PORTFOLIO_READ};
use nami_core::wealth::UnifiedPortfolioSelector;
use nami_llm::{
    build_redacted_review_context, estimate_review_cost, execute_gemini_assumption_review,
    merge_review_locks, run_deterministic_diagnostics, ExecuteReviewRequest,
};

use crate::analysis_compare::CompareRequestOptions;
use crate::analysis_nl::default_heatmap_range;
use crate::analysis_service::{
    add_named_baseline, ask_analysis, branch_from_heatmap_cell, branch_stress_run_with_request_id,
    build_chart_spec_for_run_with_baseline, compare_analysis_runs_impl,
    compare_analysis_set_with_options, complete_matrix_cell_run, create_analysis_run,
    describe_refresh, execute_multi_market_size_test, execute_review_and_rerun,
    format_deterministic_diagnostics_markdown, format_review_markdown,
    generate_sensitivity_heatmap_run, get_cached_analysis_run, load_reconciled_thread_with_runs,
    load_thread_runs, mutate_thread_atomic, options_from_saved_view, refresh_analysis_run,
    replay_analysis_run, resolve_comparison_view, upsert_thread_comparison, AskAnalysisInput,
    BranchCellOutcome, CreateAnalysisRunInput, MultiMarketSizeTestInput, ResolveComparisonInput,
    DEFAULT_ANALYSIS_OWNER,
};
use crate::mcp_wealth::was_sent;
use crate::state::AppState;

pub const MCP_APP_CHART_URI: &str = "ui://nami/analysis-chart.html";
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
pub const MCP_APP_WIDGET_HTML: &str = include_str!("../assets/mcp-analysis-widget.html");

/// Tool result carrying text fallback (`content`), compact model-visible `structuredContent`,
/// and optional widget-only `_meta` (full chart series/heatmap hidden from model tokens).
pub struct AnalysisMcpOutcome {
    pub text: String,
    pub structured: Value,
    pub meta: Option<Value>,
}

pub fn required_scope(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "get_analysis" => Some(SCOPE_PORTFOLIO_READ),
        "ask_analysis" | "visualize_analysis" | "review_analysis" | "rerun_analysis"
        | "compare_analyses" => Some(SCOPE_ANALYTICS_RUN),
        _ => None,
    }
}

pub fn is_interactive_analysis_tool(tool_name: &str) -> bool {
    required_scope(tool_name).is_some()
}

/// Official MCP Apps UI resource descriptor registered in `resources/list`.
pub fn ui_resource_descriptor(public_origin: &str) -> Value {
    json!({
        "uri": MCP_APP_CHART_URI,
        "name": "Nami Interactive Portfolio Analysis Chart",
        "description": "Self-contained interactive SVG chart widget for Nami P&L waterfalls, A->B change attribution bridges, risk-vs-capital scatter, matched-scale branch comparisons, and two-factor sensitivity heatmaps.",
        "mimeType": MCP_APP_MIME_TYPE,
        "_meta": {
            "resourceVersion": ANALYSIS_WIDGET_RESOURCE_VERSION,
            "ui": {
                "prefersBorder": true,
                "domain": public_origin,
                "csp": {
                    "connectDomains": [],
                    "resourceDomains": [],
                    "frameDomains": []
                }
            },
            "openai/ui": {
                "availableDisplayModes": ["inline", "fullscreen"]
            },
            "openai/widgetDomain": public_origin,
            "openai/widgetCSP": {
                "connect_domains": [],
                "resource_domains": [],
                "redirect_domains": [public_origin]
            },
            "openai/widgetDescription": "Interactive SVG portfolio chart renderer for Nami stress waterfalls, A->B change attribution waterfalls (Holdings & Factors), risk-vs-capital scatter, branch comparisons, and two-factor sensitivity heatmaps."
        }
    })
}

/// Serve the MCP Apps UI resource payload for `resources/read`.
pub fn ui_resource_read_response(public_origin: &str) -> Value {
    json!({
        "contents": [{
            "uri": MCP_APP_CHART_URI,
            "mimeType": MCP_APP_MIME_TYPE,
            "text": MCP_APP_WIDGET_HTML,
            "_meta": {
                "resourceVersion": ANALYSIS_WIDGET_RESOURCE_VERSION,
                "ui": {
                    "prefersBorder": true,
                    "domain": public_origin,
                    "csp": {
                        "connectDomains": [],
                        "resourceDomains": [],
                        "frameDomains": []
                    }
                },
                "openai/ui": {
                    "availableDisplayModes": ["inline", "fullscreen"]
                },
                "openai/widgetDomain": public_origin,
                "openai/widgetCSP": {
                    "connect_domains": [],
                    "resource_domains": [],
                    "redirect_domains": [public_origin]
                },
                "openai/widgetDescription": "Interactive SVG portfolio chart renderer for Nami stress waterfalls, A->B change attribution waterfalls (Holdings & Factors), risk-vs-capital scatter, branch comparisons, and two-factor sensitivity heatmaps."
            }
        }]
    })
}

fn selection_context_schema() -> Value {
    json!({
        "type": "object",
        "description": "Typed chart selection context resolved server-side (never alters financial inputs on read-only explain).",
        "properties": {
            "analysis_id": { "type": "string" },
            "run_id": { "type": "string" },
            "chart_id": { "type": "string" },
            "chart_version": { "type": "integer" },
            "mark_type": { "type": "string", "description": "e.g. heatmap_cell, waterfall_bar, comparison_delta_bar, scatter_point, frontier_point" },
            "mark_id": { "type": "string" },
            "row_idx": { "type": "integer" },
            "col_idx": { "type": "integer" },
            "x_factor": { "type": "string" },
            "x_shock_native": { "type": "number" },
            "y_factor": { "type": "string" },
            "y_shock_native": { "type": "number" },
            "comparison_id": { "type": "string" },
            "baseline_run_id": { "type": "string" },
            "target_run_id": { "type": "string" }
        }
    })
}

fn compact_comparison_structured(cmp: &AnalysisComparisonResponse, open_url: &str) -> Value {
    json!({
        "comparison_id": cmp.comparison_id,
        "analysis_id": cmp.analysis_id,
        "comparison_mode": cmp.comparison_mode,
        "ordered_run_ids": cmp.ordered_run_ids,
        "reference_run_id": cmp.reference_run_id,
        "baseline_run_id": cmp.baseline_run_id,
        "target_run_id": cmp.target_run_id,
        "baseline_hash": cmp.baseline_hash,
        "target_hash": cmp.target_hash,
        "reporting_currency": cmp.reporting_currency,
        "fx_snapshot": cmp.fx_snapshot,
        "comparability": cmp.comparability,
        "baseline_pnl_pct": cmp.baseline_pnl_pct,
        "target_pnl_pct": cmp.target_pnl_pct,
        "headline_delta_pct": cmp.headline_delta_pct,
        "baseline_pnl_reporting": cmp.baseline_pnl_reporting,
        "target_pnl_reporting": cmp.target_pnl_reporting,
        "headline_delta_reporting": cmp.headline_delta_reporting,
        "runs": cmp.runs,
        "ranking": cmp.ranking,
        "matrix": cmp.matrix,
        "threshold_evaluation": cmp.threshold_evaluation,
        "position_sizing": cmp.position_sizing,
        "missing_case_offers": cmp.missing_case_offers,
        "stale_or_missing_run_ids": cmp.stale_or_missing_run_ids,
        "coverage_warnings": cmp.coverage_warnings,
        "driver_differences": cmp.driver_differences,
        "holdings_breakdown": cmp.holdings_breakdown,
        "factors_direct_breakdown": cmp.factors_direct_breakdown,
        "factors_shapley_breakdown": cmp.factors_shapley_breakdown,
        "facts": cmp.facts,
        "deep_link_url": open_url,
        "verification_report": cmp.verification_report,
        "warnings": cmp.warnings,
    })
}

fn parse_optional_threshold_rules(
    args: &Value,
) -> Result<Option<Vec<ComparisonThresholdRule>>, String> {
    let Some(raw) = args.get("threshold_rules") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    serde_json::from_value::<Vec<ComparisonThresholdRule>>(raw.clone())
        .map(Some)
        .map_err(|e| format!("Invalid 'threshold_rules': {e}"))
}

fn parse_optional_threshold_mutation(
    args: &Value,
) -> Result<Option<ThresholdRuleMutation>, String> {
    let Some(raw) = args.get("threshold_mutation") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    serde_json::from_value::<ThresholdRuleMutation>(raw.clone())
        .map(Some)
        .map_err(|e| format!("Invalid 'threshold_mutation': {e}"))
}

fn parse_optional_sizing_request(args: &Value) -> Result<Option<PositionSizingRequest>, String> {
    let Some(raw) = args.get("sizing_request") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    serde_json::from_value::<PositionSizingRequest>(raw.clone())
        .map(Some)
        .map_err(|e| format!("Invalid 'sizing_request': {e}"))
}

fn threshold_mutation_schema() -> Value {
    json!({
        "type": "object",
        "description": "Explicit limit mutation preserving omitted rules: op ('add' | 'update' | 'remove' | 'clear_all' | 'replace_all' | 'undo'), optional rule_id, rules array, expected_settings_version for stale-tab conflict protection, and is_preview for unsaved preview.",
        "properties": {
            "op": { "type": "string", "enum": ["add", "update", "remove", "clear_all", "replace_all", "undo"] },
            "rule_id": { "type": "string" },
            "rules": threshold_rules_schema(),
            "expected_settings_version": { "type": "integer" },
            "is_preview": { "type": "boolean", "default": false }
        },
        "required": ["op"]
    })
}

fn sizing_account_constraints_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "account_id": { "type": "string" },
                "account_label": { "type": "string" },
                "tax_wrapper": { "type": "string" },
                "instrument_id": { "type": "string" },
                "total_shares": { "type": "number" },
                "locked_shares": { "type": "number" },
                "locked": { "type": "boolean" },
                "excluded": { "type": "boolean" },
                "step_shares": { "type": "number" },
                "fee_fixed_reporting": { "type": "number" },
                "fee_bps": { "type": "number" },
                "unit_price_reporting": { "type": "number" },
                "allow_fractional": { "type": "boolean" },
                "cash_available_reporting": { "type": "number" },
                "fee_currency": { "type": "string" },
                "unit_price_currency": { "type": "string" }
            },
            "required": ["account_id", "total_shares"]
        }
    })
}

fn sizing_request_schema() -> Value {
    let accts_schema = sizing_account_constraints_schema();
    json!({
        "type": "object",
        "description": "Authoritative deterministic feasible position-sizing request over a single holding + cash proceeds sleeve, supporting exact discrete units, per-account locks, lot steps, explicit fees, disconnected intervals, and side-by-side neighbor checks.",
        "properties": {
            "ticker": { "type": "string" },
            "proceeds_ticker": { "type": "string" },
            "size_unit": { "type": "string", "enum": ["pct_of_holding", "weight_pp", "shares", "cash", "lots"], "default": "pct_of_holding" },
            "increment": { "type": "number", "description": "Strictly positive step size in the requested size_unit (e.g. 0.01 for %, 100 for S$100 cash, 1 for whole shares)." },
            "objective": { "type": "string", "enum": ["smallest_change", "largest_change", "feasible_range", "min_rebound_cost", "max_selloff_protection"], "default": "smallest_change" },
            "direction": { "type": "string", "enum": ["trim", "add"], "default": "trim" },
            "lot_size": { "type": "number", "description": "Exchange lot size in shares (e.g. 10 for ten-share lots)." },
            "preview_size": { "type": "number" },
            "allow_new_runs": { "type": "boolean", "default": false },
            "min_bound": { "type": "number" },
            "max_bound": { "type": "number" },
            "locked_accounts": { "type": "array", "items": { "type": "string" } },
            "excluded_accounts": { "type": "array", "items": { "type": "string" } },
            "include_fees": { "type": "boolean", "default": false },
            "compare_sizes": { "type": "array", "items": { "type": "number" } },
            "client_tab_id": { "type": "string" },
            "preview_id": { "type": "string" },
            "gross_only_if_fees_missing": { "type": "boolean", "default": false },
            "size_currency": { "type": "string", "description": "Optional currency pinning cash-unit sizing inputs across FX switches." },
            "weight_only_research": { "type": "boolean", "default": false, "description": "Explicit opt-in for non-executable weight-only research on a quantity book." },
            "account_constraints": accts_schema
        }
    })
}

fn threshold_rules_schema() -> Value {
    json!({
        "type": "array",
        "description": "Optional user-defined protection & upside-cost rules (never defaulted). Each rule binds kind ('min_savings', 'max_upside_cost', 'min_delta_vs_baseline', 'max_drag_vs_baseline', 'min_absolute_pnl', 'max_regret'), threshold_value, unit ('reporting_money', 'pct_points', 'fraction'), optional currency, and market_role ('selloff', 'rebound', 'all') or explicit market_run_ids/market_col_keys.",
        "items": {
            "type": "object",
            "properties": {
                "rule_id": { "type": "string" },
                "label": { "type": "string" },
                "kind": { "type": "string", "enum": ["min_savings", "max_upside_cost", "min_delta_vs_baseline", "max_drag_vs_baseline", "min_absolute_pnl", "max_regret"] },
                "market_run_ids": { "type": "array", "items": { "type": "string" } },
                "market_col_keys": { "type": "array", "items": { "type": "string" } },
                "market_role": { "type": "string", "enum": ["selloff", "rebound", "all"] },
                "portfolio_row_key": { "type": "string" },
                "threshold_value": { "type": "number" },
                "currency": { "type": "string" },
                "unit": { "type": "string", "enum": ["reporting_money", "pct_points", "fraction"] }
            },
            "required": ["rule_id", "label", "kind", "threshold_value"]
        }
    })
}

fn comparison_chart_specs(
    cmp: &AnalysisComparisonResponse,
    prefer_factors: bool,
) -> Vec<AnalysisChartSpec> {
    let mut specs = Vec::new();
    if prefer_factors {
        if let Some(ref fc) = cmp.factors_chart {
            specs.push(fc.clone());
        }
        if let Some(ref hc) = cmp.holdings_chart {
            specs.push(hc.clone());
        }
    } else {
        if let Some(ref hc) = cmp.holdings_chart {
            specs.push(hc.clone());
        }
        if let Some(ref fc) = cmp.factors_chart {
            specs.push(fc.clone());
        }
    }
    if specs.is_empty() {
        specs.push(cmp.chart.clone());
    }
    specs
}

fn parse_optional_selection_context(args: &Value) -> Result<Option<SelectionContext>, String> {
    let Some(raw) = args.get("selection_context") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    if !raw.is_object() {
        return Err(
            "Invalid 'selection_context': expected a JSON object with optional analysis_id, run_id, chart_id, mark_type, mark_id, row_idx, col_idx, comparison_id, baseline_run_id, target_run_id."
                .to_string(),
        );
    }
    serde_json::from_value::<SelectionContext>(raw.clone())
        .map(Some)
        .map_err(|e| format!("Invalid 'selection_context': {e}"))
}

fn rerun_analysis_properties() -> Value {
    let mut map = serde_json::Map::new();
    let entries: [(&str, Value); 30] = [
        ("run_id", json!({ "type": "string" })),
        (
            "mode",
            json!({ "type": "string", "enum": ["replay", "branch", "branch_from_cell", "complete_matrix_cell", "test_size_across_markets", "heatmap", "review_and_rerun", "refresh"] }),
        ),
        (
            "portfolio_source_run_id",
            json!({ "type": "string", "description": "Portfolio source run ID for mode='complete_matrix_cell' (combined with shock/lock parent run_id)." }),
        ),
        (
            "comparison_id",
            json!({ "type": "string", "description": "Original saved comparison ID preserved intact when running mode='test_size_across_markets'." }),
        ),
        (
            "preview_id",
            json!({ "type": "string", "description": "Immutable server preview ID (pv_...) validated before creating children in mode='test_size_across_markets'." }),
        ),
        (
            "preview_digest",
            json!({ "type": "string", "description": "Optional SHA-256 digest matching preview_id." }),
        ),
        (
            "expected_settings_version",
            json!({ "type": "integer", "description": "Optional optimistic concurrency check against comparison settings_version." }),
        ),
        (
            "parent_run_ids",
            json!({ "type": "array", "items": { "type": "string" }, "description": "Optional explicit market parent run IDs for mode='test_size_across_markets'." }),
        ),
        (
            "proposed_weights",
            json!({ "type": "object", "additionalProperties": { "type": "number" }, "description": "Proposed normalized holdings weights for mode='test_size_across_markets'." }),
        ),
        (
            "size_label",
            json!({ "type": "string", "description": "Caption for candidate size tested across markets (e.g. 'Trim PLTR 9.80%')." }),
        ),
        (
            "reporting_currency",
            json!({ "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] }),
        ),
        (
            "factor_overrides",
            json!({ "type": "object", "additionalProperties": { "type": "number" } }),
        ),
        (
            "factor_deltas",
            json!({ "type": "object", "additionalProperties": { "type": "number" } }),
        ),
        (
            "locked_factors",
            json!({ "type": "array", "items": { "type": "string" } }),
        ),
        (
            "scoped_unlock_factors",
            json!({ "type": "array", "items": { "type": "string" } }),
        ),
        (
            "request_id",
            json!({ "type": "string", "description": "Optional idempotency key for branch_from_cell / branch / test_size_across_markets deduplication." }),
        ),
        (
            "row_idx",
            json!({ "type": "integer", "description": "Zero-based heatmap row index for mode='branch_from_cell'." }),
        ),
        (
            "col_idx",
            json!({ "type": "integer", "description": "Zero-based heatmap column index for mode='branch_from_cell'." }),
        ),
        ("selection_context", selection_context_schema()),
        (
            "complete_unspecified",
            json!({ "type": "boolean", "description": "Omit to keep the parent run's setting." }),
        ),
        (
            "apply_latest_review_patch",
            json!({ "type": "boolean", "default": false }),
        ),
        ("branch_label", json!({ "type": "string" })),
        ("x_factor", json!({ "type": "string" })),
        (
            "x_range_pct",
            json!({ "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }),
        ),
        ("y_factor", json!({ "type": "string" })),
        (
            "y_range_pct",
            json!({ "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }),
        ),
        ("focus_note", json!({ "type": "string" })),
        (
            "allow_search",
            json!({ "type": "boolean", "default": false }),
        ),
        ("max_approved_cost_usd", json!({ "type": "number" })),
        (
            "language",
            json!({ "type": "string", "enum": ["en", "ja"], "default": "en" }),
        ),
    ];
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    Value::Object(map)
}

/// Shared MCP Apps UI metadata attached to chart-producing tools and the compact gateway.
pub fn mcp_app_tool_meta(invoking: &str, invoked: &str) -> Value {
    json!({
        "ui": {
            "resourceUri": MCP_APP_CHART_URI,
            "visibility": ["model", "app"]
        },
        "openai/outputTemplate": MCP_APP_CHART_URI,
        "openai/widgetAccessible": true,
        "openai/toolInvocation/invoking": invoking,
        "openai/toolInvocation/invoked": invoked
    })
}

/// Tool definitions for the 6 cohesive interactive analysis MCP tools.
pub fn interactive_analysis_tool_definitions() -> Vec<Value> {
    let chart_output_schema = json!({
        "type": "object",
        "properties": {
            "analysis_id": { "type": "string" },
            "run_id": { "type": "string" },
            "chart_id": { "type": "string" },
            "comparison_id": { "type": "string" },
            "spec_version": { "type": "string" },
            "chart_type": { "type": "string" },
            "title": { "type": "string" },
            "subtitle": { "type": "string" },
            "reporting_currency": { "type": "string" },
            "deep_link_url": { "type": "string" }
        },
        "required": ["analysis_id", "run_id", "chart_id", "spec_version", "chart_type", "title", "reporting_currency"]
    });

    let ui_tool_meta = mcp_app_tool_meta;

    vec![
        json!({
            "name": "ask_analysis",
            "title": "Ask Nami Interactive Analysis",
            "description": "Ask open-ended English or Japanese questions about a pinned portfolio analysis run, comparison, or selected chart mark (read-only explains create 0 runs and spend $0); answer 'Why did my result change?' with signed money/pp bridges and Top-N+Other rankings; switch presentation currency without changing holdings; branch factor shocks in exact native units (log-return for USDJPY, decimal yield change for TNX) or hypothetical USD-cash trims; generate a two-factor sensitivity heatmap; diagnose 10% turnover infeasibility; or quote/run a bounded Gemini assumption review.",
            "annotations": {
                "title": "Ask Nami Interactive Analysis",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Natural-language question or instruction in English or Japanese." },
                    "analysis_id": { "type": "string", "description": "Existing durable analysis thread ID (an_...)." },
                    "run_id": { "type": "string", "description": "Explicit parent analysis run ID (anrun_...)." },
                    "comparison_id": { "type": "string", "description": "Saved comparison ID (ancmp_...) to evaluate, edit limits on, or size against." },
                    "expected_thread_version": { "type": "integer", "description": "Optional optimistic concurrency thread version." },
                    "expected_settings_version": { "type": "integer", "description": "Optional optimistic concurrency version for comparison limit settings." },
                    "threshold_mutation": threshold_mutation_schema(),
                    "sizing_request": sizing_request_schema(),
                    "preview_id": { "type": "string", "description": "Immutable server-issued preview ID (pv_...) to inspect or confirm without fallback." },
                    "preview_digest": { "type": "string", "description": "SHA-256 digest matching preview_id." },
                    "client_tab_id": { "type": "string", "description": "Per-tab identifier isolating unsaved preview selections across tabs." },
                    "is_preview": { "type": "boolean", "default": false },
                    "confirm_multi_market_test": { "type": "boolean", "default": false },
                    "portfolio_key": { "type": "string", "description": "Sample book key, or saved:<id> / group:<id>." },
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "dynamic_group_id": { "type": "string" },
                    "portfolio_holdings": { "type": "object", "additionalProperties": { "type": "number" } },
                    "portfolio_name": { "type": "string" },
                    "portfolio_nav": { "type": "number" },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
                    "as_of_date": { "type": "string" },
                    "selected_id": { "type": "string", "description": "Legacy/convenience selected holding or bar ID from chart interaction." },
                    "selected_cell": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": "Legacy/convenience [row_idx, col_idx] heatmap cell selector." },
                    "selection_context": selection_context_schema(),
                    "request_id": { "type": "string", "description": "Optional idempotency key for explicit branch actions." },
                    "scoped_unlock_factors": { "type": "array", "items": { "type": "string" } },
                    "allow_paid_review": { "type": "boolean", "default": false },
                    "allow_search": { "type": "boolean", "default": false },
                    "max_approved_cost_usd": { "type": "number" }
                },
                "required": ["prompt"]
            },
            "_meta": ui_tool_meta("Analyzing portfolio question...", "Analysis ready")
        }),
        json!({
            "name": "visualize_analysis",
            "title": "Visualize Interactive Portfolio Chart",
            "description": "Render an interactive versioned chart widget (P&L waterfall, A->B change waterfall by holdings or factors, risk-vs-capital scatter, matched-scale branch comparison, two-factor sensitivity heatmap, loss distribution, risk-vs-turnover frontier, allocation/liquidity, or NAV/drawdown) directly inside MCP Apps hosts and Nami Web with full PNG/CSV export and accessible table fallback. Zero AI cost.",
            "annotations": {
                "title": "Visualize Interactive Portfolio Chart",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Durable analysis run ID (anrun_...)." },
                    "analysis_id": { "type": "string", "description": "Durable analysis thread ID (an_...)." },
                    "comparison_id": { "type": "string", "description": "Persisted comparison ID (ancmp_...) to re-render with full saved membership." },
                    "baseline_run_id": { "type": "string", "description": "Explicit baseline run A for A->B change waterfall or scenario_comparison baseline precedence." },
                    "target_run_id": { "type": "string", "description": "Explicit target run B for A->B change waterfall." },
                    "reference_run_id": { "type": "string", "description": "Explicit reference portfolio run for multi-market matched matrix diffs." },
                    "comparison_mode": { "type": "string", "enum": ["pairwise", "multi_case", "matrix", "matrix_2x2"] },
                    "sort_metric": { "type": "string", "enum": ["smallest_loss", "largest_loss", "signed_pnl"], "default": "smallest_loss" },
                    "threshold_rules": threshold_rules_schema(),
                    "threshold_mutation": threshold_mutation_schema(),
                    "sizing_request": sizing_request_schema(),
                    "expected_settings_version": { "type": "integer" },
                    "client_tab_id": { "type": "string" },
                    "preview_id": { "type": "string" },
                    "is_preview": { "type": "boolean", "default": false },
                    "chart_type": {
                        "type": "string",
                        "enum": [
                            "pnl_waterfall",
                            "risk_vs_capital_scatter",
                            "scenario_comparison",
                            "sensitivity_heatmap",
                            "loss_distribution",
                            "risk_turnover_frontier",
                            "allocation_liquidity",
                            "nav_drawdown"
                        ],
                        "default": "pnl_waterfall"
                    },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
                    "top_n": { "type": "integer", "minimum": 1, "maximum": 20 },
                    "ranking_mode": { "type": "string", "enum": ["abs_delta", "helped_most", "hurt_most"], "default": "abs_delta" },
                    "group_by": { "type": "string", "enum": ["holding", "factor", "account"], "default": "holding" },
                    "factor_method": { "type": "string", "enum": ["direct", "shapley"], "default": "direct" },
                    "expand_other": { "type": "boolean", "default": false },
                    "swap": { "type": "boolean", "default": false },
                    "selected_id": { "type": "string" },
                    "compare_run_ids": { "type": "array", "items": { "type": "string" } },
                    "language": { "type": "string", "enum": ["en", "ja"], "default": "en" },
                    "portfolio_key": { "type": "string", "description": "Sample book key, or saved:<id> / group:<id>." },
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "dynamic_group_id": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "scenario_key": { "type": "string" }
                }
            },
            "outputSchema": chart_output_schema,
            "_meta": ui_tool_meta("Rendering interactive portfolio chart...", "Interactive chart ready")
        }),
        json!({
            "name": "review_analysis",
            "title": "Review Assumptions (Deterministic or Ask Gemini)",
            "description": "Audit active scenario assumptions as of the original date. Modes: 'deterministic' ($0 local unit/sign/overlap/coverage diagnostics), 'estimate' ($0 preflight cost quote + daily remaining budget), or 'gemini' (1 bounded redacted assumption review respecting all user locks; never forwards holdings/balances/PII).",
            "annotations": {
                "title": "Review Assumptions (Deterministic or Ask Gemini)",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "mode": { "type": "string", "enum": ["deterministic", "estimate", "gemini"], "default": "estimate" },
                    "focus_note": { "type": "string" },
                    "locked_factors": { "type": "array", "items": { "type": "string" } },
                    "allow_search": { "type": "boolean", "default": false },
                    "max_approved_cost_usd": { "type": "number" },
                    "comparison_id": { "type": "string" },
                    "language": { "type": "string", "enum": ["en", "ja"], "default": "en" }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "rerun_analysis",
            "title": "Replay, Branch, Branch From Cell, Complete Matrix Cell, Heatmap, Check-and-Rerun, or Refresh",
            "description": "Strictly separated run operations: 'replay' ($0 identical pinned inputs/seed), 'branch' (new immutable child run from validated overrides/deltas or latest Gemini patch), 'branch_from_cell' (create exactly 1 idempotent child run from heatmap row_idx/col_idx with explicit scoped_unlock_factors for locked axes and request_id dedup), 'complete_matrix_cell' (create or deduplicate the single missing matched case in a 2x2 Portfolio x Shocks matrix using run_id shocks/locks + portfolio_source_run_id holdings at $0), 'heatmap' (exact <=7x7 two-factor sensitivity grid), 'review_and_rerun' (1 bounded Gemini review + 1 engine rerun keeping locks & original date), or 'refresh' (explicit latest-price update with date diff).",
            "annotations": {
                "title": "Rerun Analysis Branch",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": rerun_analysis_properties(),
                "required": ["mode"]
            },
            "_meta": ui_tool_meta("Running quantitative engine...", "Updated analysis ready")
        }),
        json!({
            "name": "get_analysis",
            "title": "Get Analysis Run, Thread, or Catalog Diagnostics",
            "description": "Retrieve a durable immutable analysis run, cross-client thread history (including persisted comparisons), list recent analyses, or inspect live MCP catalog compatibility diagnostics (action='diagnostics', returning catalog_version, engine_version, build_revision, resource_version, schema_fingerprint, capability flags, and live parameter schemas). Zero AI cost.",
            "annotations": {
                "title": "Get Analysis or Diagnostics",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["get", "list", "diagnostics"], "default": "get" },
                    "analysis_id": { "type": "string" },
                    "run_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "compare_analyses",
            "title": "Compare Analysis Branches Side by Side (2x2 Matrix, Ranking & A -> B Change Bridge)",
            "description": "Compare 2 to 6 ordered runs (automatically detecting matched Portfolio x Market-Assumptions 2x2 matrices, missing-cell completion offers, interaction deltas, and multi-case rankings) or an explicit baseline A -> target B pair, or reopen a persisted comparison_id on matched scales with signed reporting-currency and percentage-point deltas, reconciled Top-N+Other holdings waterfall, separate direct & Conditional Shapley factor bridges, comparability checks, swap/expand controls, and cross-client persisted deep links. Zero AI cost.",
            "annotations": {
                "title": "Compare Analysis Branches",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "baseline_run_id": { "type": "string", "description": "Explicit ordered baseline run ID (Case A)." },
                    "target_run_id": { "type": "string", "description": "Explicit ordered target run ID (Case B)." },
                    "reference_run_id": { "type": "string", "description": "Explicit reference portfolio run for matched multi-market diffs." },
                    "comparison_id": { "type": "string", "description": "Persisted comparison ID (ancmp_...) to reopen or pivot without losing saved membership." },
                    "run_ids": { "type": "array", "items": { "type": "string" }, "minItems": 2, "maxItems": 6 },
                    "analysis_id": { "type": "string" },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
                    "top_n": { "type": "integer", "minimum": 1, "maximum": 20 },
                    "ranking_mode": { "type": "string", "enum": ["abs_delta", "helped_most", "hurt_most"], "default": "abs_delta" },
                    "group_by": { "type": "string", "enum": ["holding", "factor", "account"], "default": "holding" },
                    "factor_method": { "type": "string", "enum": ["direct", "shapley"], "default": "direct" },
                    "expand_other": { "type": "boolean", "default": false },
                    "swap": { "type": "boolean", "default": false },
                    "comparison_mode": { "type": "string", "enum": ["pairwise", "multi_case", "matrix", "matrix_2x2"] },
                    "sort_metric": { "type": "string", "enum": ["smallest_loss", "largest_loss", "signed_pnl"], "default": "smallest_loss" },
                    "asks_why_interaction": { "type": "boolean", "default": false },
                    "threshold_rules": threshold_rules_schema(),
                    "threshold_mutation": threshold_mutation_schema(),
                    "sizing_request": sizing_request_schema(),
                    "expected_settings_version": { "type": "integer" },
                    "client_tab_id": { "type": "string" },
                    "preview_id": { "type": "string" },
                    "is_preview": { "type": "boolean", "default": false },
                    "selected_mark_id": { "type": "string" },
                    "persist": { "type": "boolean", "default": true },
                    "selection_context": selection_context_schema(),
                    "language": { "type": "string", "enum": ["en", "ja"], "default": "en" }
                }
            },
            "_meta": ui_tool_meta("Building side-by-side comparison...", "Comparison ready")
        }),
    ]
}

fn format_chart_markdown_table(spec: &AnalysisChartSpec, open_url: &str) -> String {
    let mut md = String::new();
    md.push_str(&format!("**{}**\n{}\n\n", spec.title, spec.subtitle));
    if !spec.table_columns.is_empty() && !spec.table_rows.is_empty() {
        md.push_str("| ");
        md.push_str(&spec.table_columns.join(" | "));
        md.push_str(" |\n| ");
        md.push_str(
            &spec
                .table_columns
                .iter()
                .map(|_| "---")
                .collect::<Vec<_>>()
                .join(" | "),
        );
        md.push_str(" |\n");
        for row in spec.table_rows.iter().take(25) {
            md.push_str("| ");
            md.push_str(&row.join(" | "));
            md.push_str(" |\n");
        }
        md.push('\n');
    }
    md.push_str(&format!(
        "Run `{}` · Currency `{}` · Pricing `{}` · Factor `{}` · [Open in Nami]({open_url})\n",
        spec.run_id,
        spec.reporting_currency,
        spec.provenance
            .effective_pricing_date
            .as_deref()
            .unwrap_or("n/a"),
        spec.provenance
            .effective_factor_date
            .as_deref()
            .unwrap_or("n/a"),
    ));
    md
}

/// A misread date must fail: dropping it would price a historical question at today's close.
fn parse_as_of_date(args: &Value) -> Result<Option<NaiveDate>, String> {
    match args.get("as_of_date") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
            .map(Some)
            .ok_or_else(|| format!("Invalid 'as_of_date' {v}: use YYYY-MM-DD.")),
    }
}

/// The chart's data as plain rows, for hosts that cannot open the chart.
fn chart_table(spec: &AnalysisChartSpec) -> Value {
    json!({
        "chart_id": spec.chart_id,
        "chart_type": spec.chart_type,
        "title": spec.title,
        "columns": spec.table_columns,
        "rows": spec.table_rows.iter().take(25).collect::<Vec<_>>(),
        "total_rows": spec.table_rows.len(),
    })
}

/// The sample book named by `portfolio_key`. `saved:` and `group:` keys go to the selector.
fn sample_book_from_args(args: &Value) -> Result<Option<Portfolio>, String> {
    let Some(key) = args.get("portfolio_key").and_then(Value::as_str) else {
        return Ok(None);
    };
    let other = [
        "portfolio_id",
        "group_id",
        "dynamic_group_id",
        "portfolio_holdings",
    ]
    .into_iter()
    .find(|name| args.get(name).is_some_and(|v| !v.is_null()));
    if let Some(other) = other {
        return Err(format!("Give either portfolio_key or {other}, not both."));
    }
    if key.starts_with("saved:") || key.starts_with("group:") {
        return Ok(None);
    }
    get_sample_portfolio(key)
        .map(Some)
        .map_err(|e| e.to_string())
}

fn selector_from_args(args: &Value) -> Result<Option<UnifiedPortfolioSelector>, String> {
    let key = args.get("portfolio_key").and_then(Value::as_str);
    let pid = args
        .get("portfolio_id")
        .and_then(Value::as_str)
        .map(|s| s.strip_prefix("saved:").unwrap_or(s))
        .or_else(|| key.and_then(|k| k.strip_prefix("saved:")))
        .map(str::to_string);
    let gid = args
        .get("group_id")
        .and_then(Value::as_str)
        .or_else(|| key.and_then(|k| k.strip_prefix("group:")))
        .map(str::to_string);
    let dgid = args
        .get("dynamic_group_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    // Next to a sample or inline book a name is only a label.
    let sent = |key| args.as_object().is_some_and(|sent| was_sent(sent, key));
    let name = args
        .get("portfolio_name")
        .and_then(Value::as_str)
        .filter(|_| pid.is_none() && gid.is_none() && dgid.is_none() && sent("portfolio_name"))
        .filter(|_| !sent("portfolio_key") && !sent("portfolio_holdings"))
        .map(str::to_string);
    if pid.is_none() && gid.is_none() && dgid.is_none() && name.is_none() {
        return Ok(None);
    }
    let as_of = parse_as_of_date(args)?;
    Ok(Some(UnifiedPortfolioSelector {
        portfolio_id: pid,
        group_id: gid,
        dynamic_group_id: dgid,
        portfolio_name: name,
        reporting_currency: args
            .get("reporting_currency")
            .and_then(Value::as_str)
            .map(str::to_string),
        as_of_date: as_of,
        include_proxies: true,
        ..Default::default()
    }))
}

/// Execute any of the 6 cohesive interactive analysis MCP tools.
pub async fn dispatch_interactive_analysis_tool(
    state: &AppState,
    public_origin: &str,
    tool_name: &str,
    args: &Value,
    total_advertised_tools: usize,
    ctx: Option<&crate::context::RequestContext>,
) -> std::result::Result<AnalysisMcpOutcome, String> {
    if !state.config.interactive_analysis_enabled {
        return Err(
            "Interactive portfolio analysis is disabled (INTERACTIVE_ANALYSIS_ENABLED=false)."
                .to_string(),
        );
    }

    match tool_name {
        "ask_analysis" => Box::pin(async {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required 'prompt' argument.".to_string())?
                .to_string();
            let sample = sample_book_from_args(args)?;
            let portfolio_holdings = args
                .get("portfolio_holdings")
                .and_then(Value::as_object)
                .map(|obj| {
                    let mut m = IndexMap::new();
                    for (k, v) in obj {
                        if let Some(f) = v.as_f64() {
                            m.insert(k.to_ascii_uppercase(), f);
                        }
                    }
                    m
                });
            let selected_cell = match args.get("selected_cell") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) if a.len() == 2 => {
                    let r = a[0].as_u64().ok_or_else(|| {
                        "Invalid 'selected_cell': row index must be a non-negative integer."
                            .to_string()
                    })? as usize;
                    let c = a[1].as_u64().ok_or_else(|| {
                        "Invalid 'selected_cell': column index must be a non-negative integer."
                            .to_string()
                    })? as usize;
                    Some((r, c))
                }
                Some(_) => {
                    return Err(
                        "Invalid 'selected_cell': expected a 2-element integer array [row_idx, col_idx]."
                            .to_string(),
                    );
                }
            };
            let as_of_date = parse_as_of_date(args)?;
            let selection_context = parse_optional_selection_context(args)?;
            let threshold_mutation = parse_optional_threshold_mutation(args)?;
            let sizing_request = parse_optional_sizing_request(args)?;
            let scoped_unlock_factors: Vec<String> = args
                .get("scoped_unlock_factors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let allow_paid_review = args
                .get("allow_paid_review")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if allow_paid_review {
                if let Some(req_ctx) = ctx {
                    state
                        .check_llm_limit(req_ctx)
                        .map_err(|e| {
                            format!(
                                "{:?}: {}",
                                e.status,
                                e.body["detail"].as_str().unwrap_or("Rate limit exceeded.")
                            )
                        })?;
                }
            }
            let resp = Box::pin(ask_analysis(
                state,
                DEFAULT_ANALYSIS_OWNER,
                AskAnalysisInput {
                    prompt,
                    analysis_id: args
                        .get("analysis_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    run_id: args
                        .get("run_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    comparison_id: args
                        .get("comparison_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    expected_thread_version: args
                        .get("expected_thread_version")
                        .and_then(Value::as_u64),
                    expected_settings_version: args
                        .get("expected_settings_version")
                        .and_then(Value::as_u64),
                    threshold_mutation,
                    sizing_request,
                    preview_id: args
                        .get("preview_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    preview_digest: args
                        .get("preview_digest")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    client_tab_id: args
                        .get("client_tab_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    is_preview: args
                        .get("is_preview")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    confirm_multi_market_test: args
                        .get("confirm_multi_market_test")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    selector: selector_from_args(args)?,
                    portfolio_name: args
                        .get("portfolio_name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| sample.as_ref().map(|p| p.name.clone())),
                    portfolio_holdings: sample.map(|p| p.holdings).or(portfolio_holdings),
                    portfolio_nav: args.get("portfolio_nav").and_then(Value::as_f64),
                    reporting_currency: args
                        .get("reporting_currency")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    as_of_date,
                    selected_id: args
                        .get("selected_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    selected_cell,
                    selection_context,
                    request_id: args
                        .get("request_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    scoped_unlock_factors,
                    allow_paid_review: args
                        .get("allow_paid_review")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    allow_search: args
                        .get("allow_search")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    max_approved_cost_usd: args
                        .get("max_approved_cost_usd")
                        .and_then(Value::as_f64),
                    client_surface: Some("mcp".to_string()),
                },
            ))
            .await
            .map_err(crate::mcp::api_error_text)?;

            let open_url = format!("{public_origin}{}", resp.deep_link_path);
            let mut text = resp.answer_markdown.clone();
            if !resp.charts.is_empty() {
                for ch in &resp.charts {
                    text.push_str("\n\n");
                    text.push_str(&format_chart_markdown_table(ch, &open_url));
                }
            } else if let Some(ref ch) = resp.chart {
                text.push_str("\n\n");
                text.push_str(&format_chart_markdown_table(ch, &open_url));
            } else {
                text.push_str(&format!("\n\n[Open in Nami]({open_url})"));
            }

            let meta = resp.chart.as_ref().map(|ch| {
                json!({
                    "chart_spec": ch,
                    "chart_specs": resp.charts,
                    "comparison": resp.comparison,
                    "selection_context": resp.selection_context,
                    "open_in_nami_url": open_url,
                })
            });
            let reporting_currency = resp
                .reporting_currency
                .clone()
                .or_else(|| resp.chart.as_ref().map(|c| c.reporting_currency.clone()))
                .or_else(|| resp.facts.first().map(|f| f.currency.clone()))
                .or_else(|| {
                    args.get("reporting_currency")
                        .and_then(Value::as_str)
                        .map(|s| s.to_ascii_uppercase())
                })
                .unwrap_or_else(|| "USD".to_string());
            let chart_tables: Vec<Value> = if resp.charts.is_empty() {
                resp.chart.iter().map(chart_table).collect()
            } else {
                resp.charts.iter().map(chart_table).collect()
            };
            let structured = json!({
                "analysis_id": resp.analysis_id,
                "run_id": resp.run_id,
                "parent_run_id": resp.parent_run_id,
                "chart_id": resp.chart_id,
                "comparison_id": resp.comparison_id,
                "chart_ids": resp.charts.iter().map(|c| &c.chart_id).collect::<Vec<_>>(),
                "chart_types": resp.charts.iter().map(|c| &c.chart_type).collect::<Vec<_>>(),
                "answer_markdown": resp.answer_markdown,
                "chart_tables": chart_tables,
                "scope_label": resp.scope_label,
                "reporting_currency": reporting_currency,
                "input_pin_hash": resp.input_pin_hash,
                "data_complete": resp.data_complete,
                "fx_snapshot": resp.fx_snapshot,
                "selection_context": resp.selection_context,
                "thread_version": resp.thread_version,
                "operation_kind": resp.operation_kind,
                "action_kind": resp.action.kind,
                "facts": resp.facts,
                "assumption_diff": resp.assumption_diff,
                "comparison": resp.comparison.as_ref().map(|c| compact_comparison_structured(c, &open_url)),
                "preview_id": resp.preview_id,
                "preview_digest": resp.preview_digest,
                "predicted_vs_actual": resp.predicted_vs_actual,
                "verification_status": resp.verification_status,
                "verification_summary": resp.verification_summary,
                "partial_failures": resp.partial_failures,
                "original_comparison_id": resp.original_comparison_id,
                "clarification": resp.clarification,
                "cost_quote": resp.cost_quote,
                "actual_cost_usd": resp.actual_cost_usd,
                "review": resp.review,
                "deep_link_url": open_url,
                "warnings": resp.warnings,
            });
            Ok(AnalysisMcpOutcome {
                text,
                structured,
                meta,
            })
        })
        .await,

        "visualize_analysis" => Box::pin(async {
            let lang_opt = args.get("language").and_then(Value::as_str).map(str::to_string);
            let lang = lang_opt.as_deref().unwrap_or("en");
            // Phase 75–77: Resolve saved comparison views with FULL ordered membership via the
            // shared comparison service (`persist: false`, never overwriting saved run_ids!).
            let cmp_id_arg = args.get("comparison_id").and_then(Value::as_str);
            let base_id_arg = args.get("baseline_run_id").and_then(Value::as_str);
            let targ_id_arg = args.get("target_run_id").and_then(Value::as_str);
            if cmp_id_arg.is_some() || (base_id_arg.is_some() && targ_id_arg.is_some()) {
                let extra_ids: Vec<String> = args
                    .get("compare_run_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let threshold_rules = parse_optional_threshold_rules(args)?;
                let threshold_mutation = parse_optional_threshold_mutation(args)?;
                let sizing_request = parse_optional_sizing_request(args)?;
                let group_by_arg = args
                    .get("group_by")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let cmp = resolve_comparison_view(
                    state,
                    DEFAULT_ANALYSIS_OWNER,
                    ResolveComparisonInput {
                        comparison_id: cmp_id_arg.map(str::to_string),
                        analysis_id: args
                            .get("analysis_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        run_ids: extra_ids,
                        baseline_run_id: base_id_arg.map(str::to_string),
                        target_run_id: targ_id_arg.map(str::to_string),
                        reference_run_id: args
                            .get("reference_run_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        reporting_currency: args
                            .get("reporting_currency")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        top_n: args
                            .get("top_n")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize),
                        ranking_mode: args
                            .get("ranking_mode")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        group_by: group_by_arg.clone(),
                        factor_method: args
                            .get("factor_method")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        expand_other: args.get("expand_other").and_then(Value::as_bool),
                        swap: args.get("swap").and_then(Value::as_bool).unwrap_or(false),
                        selected_mark_id: args
                            .get("selected_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        comparison_mode: args
                            .get("comparison_mode")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        sort_metric: args
                            .get("sort_metric")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        asks_why_interaction: false,
                        threshold_rules,
                        threshold_mutation,
                        sizing_request,
                        expected_settings_version: args
                            .get("expected_settings_version")
                            .and_then(Value::as_u64),
                        client_tab_id: args
                            .get("client_tab_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        preview_id: args
                            .get("preview_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        is_preview: args
                            .get("is_preview")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        language: lang_opt,
                        persist: false,
                    },
                )
                .await
                .map_err(crate::mcp::api_error_text)?;
                let prefer_factors = group_by_arg.as_deref() == Some("factor")
                    || (group_by_arg.is_none()
                        && cmp
                            .persisted_view
                            .as_ref()
                            .is_some_and(|p| p.active_tab == "factors"));
                let specs = comparison_chart_specs(&cmp, prefer_factors);
                let primary_spec = specs[0].clone();
                let open_url = format!(
                    "{public_origin}{}",
                    cmp.deep_link_path
                        .as_deref()
                        .unwrap_or(&primary_spec.deep_link_path)
                );
                let text = format!(
                    "{}\n{}",
                    cmp.summary_markdown,
                    format_chart_markdown_table(&primary_spec, &open_url)
                );
                let mut structured = compact_comparison_structured(&cmp, &open_url);
                if let Some(obj) = structured.as_object_mut() {
                    obj.insert("run_id".to_string(), json!(primary_spec.run_id));
                    obj.insert("chart_id".to_string(), json!(primary_spec.chart_id));
                    obj.insert("spec_version".to_string(), json!(primary_spec.spec_version));
                    obj.insert("chart_type".to_string(), json!(primary_spec.chart_type));
                    obj.insert("title".to_string(), json!(primary_spec.title));
                    obj.insert("subtitle".to_string(), json!(primary_spec.subtitle));
                    obj.insert("provenance".to_string(), json!(primary_spec.provenance));
                }
                let meta = Some(json!({
                    "chart_spec": primary_spec,
                    "chart_specs": specs,
                    "comparison": cmp,
                    "open_in_nami_url": open_url,
                }));
                return Ok(AnalysisMcpOutcome {
                    text,
                    structured,
                    meta,
                });
            }

            let ctype: AnalysisChartType = args
                .get("chart_type")
                .and_then(Value::as_str)
                .map(|s| {
                    serde_json::from_value(Value::String(s.to_string())).map_err(|_| {
                        format!(
                            "Invalid chart_type '{s}'. Supported: pnl_waterfall, risk_vs_capital_scatter, scenario_comparison, sensitivity_heatmap, loss_distribution, risk_turnover_frontier, allocation_liquidity, nav_drawdown."
                        )
                    })
                })
                .transpose()?
                .unwrap_or(AnalysisChartType::PnlWaterfall);

            let run = if let Some(rid) = args.get("run_id").and_then(Value::as_str) {
                get_cached_analysis_run(state, DEFAULT_ANALYSIS_OWNER, rid)
                    .await
                    .map_err(crate::mcp::api_error_text)?
                    .ok_or_else(|| format!("Analysis run '{rid}' not found."))?
            } else if let Some(aid) = args.get("analysis_id").and_then(Value::as_str) {
                let th = state
                    .store
                    .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, aid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Analysis thread '{aid}' not found."))?;
                get_cached_analysis_run(state, DEFAULT_ANALYSIS_OWNER, &th.active_run_id)
                    .await
                    .map_err(crate::mcp::api_error_text)?
                    .ok_or_else(|| format!("Active run '{}' not found.", th.active_run_id))?
            } else {
                let sample = sample_book_from_args(args)?;
                create_analysis_run(
                    state,
                    DEFAULT_ANALYSIS_OWNER,
                    CreateAnalysisRunInput {
                        selector: selector_from_args(args)?,
                        portfolio_name: sample.as_ref().map(|p| p.name.clone()),
                        portfolio_holdings: sample.map(|p| p.holdings),
                        scenario_key: args
                            .get("scenario_key")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        reporting_currency: args
                            .get("reporting_currency")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        language: Some(lang.to_string()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(crate::mcp::api_error_text)?
            };

            let mut compared = Vec::new();
            let mut missing_compare_ids = Vec::new();
            if let Some(arr) = args.get("compare_run_ids").and_then(Value::as_array) {
                for v in arr {
                    if let Some(cid) = v.as_str() {
                        if let Some(r) =
                            get_cached_analysis_run(state, DEFAULT_ANALYSIS_OWNER, cid)
                                .await
                                .map_err(crate::mcp::api_error_text)?
                        {
                            compared.push(r);
                        } else {
                            missing_compare_ids.push(cid.to_string());
                        }
                    }
                }
            }
            add_named_baseline(state, base_id_arg, &run, &mut compared, lang)
                .await
                .map_err(crate::mcp::api_error_text)?;
            let mut spec = build_chart_spec_for_run_with_baseline(
                &run,
                ctype,
                args.get("reporting_currency").and_then(Value::as_str),
                args.get("top_n")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
                args.get("group_by").and_then(Value::as_str),
                args.get("selected_id").and_then(Value::as_str),
                base_id_arg,
                lang,
                &compared,
            );
            if !missing_compare_ids.is_empty() {
                spec.warnings.push(format!(
                    "Requested compare_run_ids not found or expired: {} (never silently substituted).",
                    missing_compare_ids.join(", ")
                ));
            }
            let open_url = format!("{public_origin}{}", spec.deep_link_path);
            let text = format_chart_markdown_table(&spec, &open_url);
            let structured = json!({
                "analysis_id": run.analysis_id,
                "run_id": spec.run_id,
                "baseline_run_id": base_id_arg.or_else(|| spec.compared_run_ids.first().map(String::as_str)),
                "ordered_run_ids": spec.compared_run_ids,
                "stale_or_missing_run_ids": missing_compare_ids,
                "chart_id": spec.chart_id,
                "spec_version": spec.spec_version,
                "chart_type": spec.chart_type,
                "chart_tables": [chart_table(&spec)],
                "title": spec.title,
                "subtitle": spec.subtitle,
                "reporting_currency": spec.reporting_currency,
                "deep_link_url": open_url,
                "provenance": spec.provenance,
                "warnings": spec.warnings,
            });
            let meta = Some(json!({
                "chart_spec": spec,
                "open_in_nami_url": open_url,
            }));
            Ok(AnalysisMcpOutcome {
                text,
                structured,
                meta,
            })
        })
        .await,

        "review_analysis" => Box::pin(async {
            let rid = args
                .get("run_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required 'run_id'.".to_string())?;
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("estimate");
            let lang = args.get("language").and_then(Value::as_str).unwrap_or("en");
            let focus = args.get("focus_note").and_then(Value::as_str);
            let allow_search = args
                .get("allow_search")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let locks: Vec<String> = args
                .get("locked_factors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let run = state
                .store
                .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Analysis run '{rid}' not found."))?;
            let diags = run_deterministic_diagnostics(&run);
            let merged_locks = merge_review_locks(&run.locked_factors, &locks);
            let mut rctx = build_redacted_review_context(&run, focus, &diags);
            rctx.locked_factors = merged_locks.clone();
            let quote =
                estimate_review_cost(state.store.as_ref(), &state.config, &rctx, allow_search)
                    .await;

            match mode {
                "deterministic" | "estimate" => {
                    let md = format_deterministic_diagnostics_markdown(&diags, &quote, lang);
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "mode": mode,
                            "run_id": run.run_id,
                            "selected_run_label": run.branch_label,
                            "comparison_id": args.get("comparison_id").and_then(Value::as_str),
                            "preserved_locks": merged_locks,
                            "cutoff_pricing_date": run.effective_pricing_date,
                            "cutoff_factor_date": run.effective_factor_date,
                            "redacted_scope": "factor_shocks_and_market_stats_only",
                            "deterministic_diagnostics": diags,
                            "cost_quote": quote,
                        }),
                        meta: None,
                    })
                }
                "gemini" => {
                    if let Some(req_ctx) = ctx {
                        state
                            .check_llm_limit(req_ctx)
                            .map_err(|e| {
                                format!(
                                    "{:?}: {}",
                                    e.status,
                                    e.body["detail"].as_str().unwrap_or("Rate limit exceeded.")
                                )
                            })?;
                    }
                    let rev = execute_gemini_assumption_review(ExecuteReviewRequest {
                        run: &run,
                        focus_note: focus,
                        extra_locked_factors: &locks,
                        allow_search,
                        max_approved_cost_usd: args
                            .get("max_approved_cost_usd")
                            .and_then(Value::as_f64),
                        review_cache: &state.analysis_review_cache,
                        store: state.store.clone(),
                        transport: state.gemini_transport.clone(),
                        config: &state.config,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                    state.remember_run_review(&run.run_id, rev.clone());
                    let md = format_review_markdown(&rev, lang);
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "mode": "gemini",
                            "run_id": run.run_id,
                            "selected_run_label": run.branch_label,
                            "preserved_locks": merged_locks,
                            "cost_quote": quote,
                            "review": rev,
                        }),
                        meta: None,
                    })
                }
                other => Err(format!(
                    "Invalid review mode '{other}'. Valid modes: deterministic, estimate, gemini."
                )),
            }
        })
        .await,

        "rerun_analysis" => Box::pin(async {
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required 'mode'.".to_string())?;
            let lang = args.get("language").and_then(Value::as_str).unwrap_or("en");
            if mode == "test_size_across_markets" {
                let cmp_id = args
                    .get("comparison_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let preview_id = args
                    .get("preview_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let preview_digest = args
                    .get("preview_digest")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let expected_settings_version = args
                    .get("expected_settings_version")
                    .and_then(Value::as_u64);
                let parent_ids: Vec<String> = args
                    .get("parent_run_ids")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut proposed = IndexMap::new();
                if let Some(obj) = args.get("proposed_weights").and_then(Value::as_object) {
                    for (k, v) in obj {
                        if let Some(f) = v.as_f64() {
                            proposed.insert(k.to_ascii_uppercase(), f);
                        }
                    }
                }
                let size_lbl = args
                    .get("size_label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let req_id = args
                    .get("request_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let rep_ccy = args
                    .get("reporting_currency")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let outcome = Box::pin(execute_multi_market_size_test(
                    state,
                    DEFAULT_ANALYSIS_OWNER,
                    MultiMarketSizeTestInput {
                        comparison_id: cmp_id,
                        preview_id,
                        preview_digest,
                        expected_settings_version,
                        parent_run_ids: parent_ids,
                        proposed_weights: proposed,
                        size_label: size_lbl,
                        request_id: req_id,
                        reporting_currency: rep_ccy,
                        lang: lang.to_string(),
                    },
                ))
                .await
                .map_err(crate::mcp::api_error_text)?;
                let open_url = outcome
                    .new_comparison
                    .as_ref()
                    .and_then(|c| c.deep_link_path.as_deref())
                    .map(|p| format!("{public_origin}{p}"))
                    .unwrap_or_else(|| format!("{public_origin}/"));
                let meta = outcome.new_comparison.as_ref().map(|c| {
                    let primary = c.holdings_chart.clone().unwrap_or_else(|| c.chart.clone());
                    json!({
                        "chart_spec": primary,
                        "comparison": c,
                        "open_in_nami_url": open_url,
                        "verification_status": outcome.verification_status,
                        "verification_summary": outcome.verification_summary,
                        "predicted_vs_actual": outcome.predicted_vs_actual,
                        "partial_failures": outcome.partial_failures,
                    })
                });
                let mut text = outcome.summary_markdown;
                if let Some(ref c) = outcome.new_comparison {
                    let primary = c.holdings_chart.as_ref().unwrap_or(&c.chart);
                    text.push_str("\n\n");
                    text.push_str(&format_chart_markdown_table(primary, &open_url));
                }
                let created_runs_summary: Vec<Value> = outcome
                    .created_runs
                    .iter()
                    .map(|r| {
                        let prov = r.sizing_provenance();
                        json!({
                            "run_id": r.run_id,
                            "parent_run_id": r.parent_run_id,
                            "branch_label": r.branch_label,
                            "holdings_basis": r.holdings_basis,
                            "holdings_weights": r.holdings_weights,
                            "resolved_position_count": r.resolved_positions.len(),
                            "sizing_provenance": prov,
                        })
                    })
                    .collect();
                return Ok(AnalysisMcpOutcome {
                    text,
                    structured: json!({
                        "operation_kind": "branch",
                        "original_comparison_id": outcome.original_comparison_id,
                        "preview_id": outcome.preview_id,
                        "preview_digest": outcome.preview_digest,
                        "created_run_ids": outcome.created_runs.iter().map(|r| &r.run_id).collect::<Vec<_>>(),
                        "created_runs": created_runs_summary,
                        "predicted_vs_actual": outcome.predicted_vs_actual,
                        "verification_status": outcome.verification_status,
                        "verification_summary": outcome.verification_summary,
                        "idempotent_hits": outcome.idempotent_hits,
                        "partial_failures": outcome.partial_failures,
                        "new_comparison": outcome.new_comparison.as_ref().map(|c| compact_comparison_structured(c, &open_url)),
                        "deep_link_url": open_url,
                        "actual_cost_usd": 0.0,
                    }),
                    meta,
                });
            }
            let rid = args
                .get("run_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required 'run_id'.".to_string())?;
            let parent = state
                .store
                .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Analysis run '{rid}' not found."))?;

            match mode {
                "replay" => {
                    let (replayed, md, verification) =
                        replay_analysis_run(state, DEFAULT_ANALYSIS_OWNER, &parent)
                            .await
                            .map_err(crate::mcp::api_error_text)?;
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "operation_kind": "replay",
                            "run_id": replayed.run_id,
                            "input_pin_hash": replayed.input_pin_hash,
                            "replay_verification": verification,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: None,
                    })
                }
                "branch" => {
                    let mut overrides = IndexMap::new();
                    if let Some(obj) = args.get("factor_overrides").and_then(Value::as_object) {
                        for (k, v) in obj {
                            if let Some(f) = v.as_f64() {
                                overrides.insert(k.to_ascii_uppercase(), f);
                            }
                        }
                    }
                    let mut deltas = IndexMap::new();
                    if let Some(obj) = args.get("factor_deltas").and_then(Value::as_object) {
                        for (k, v) in obj {
                            if let Some(f) = v.as_f64() {
                                deltas.insert(k.to_ascii_uppercase(), f);
                            }
                        }
                    }
                    let mut locks: Vec<String> = args
                        .get("locked_factors")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut lbl = args
                        .get("branch_label")
                        .and_then(Value::as_str)
                        .unwrap_or("Branched Case")
                        .to_string();
                    if args
                        .get("apply_latest_review_patch")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        && overrides.is_empty()
                    {
                        if let Some(patch) = state
                            .get_run_reviews(&parent.run_id)
                            .into_iter()
                            .rev()
                            .find_map(|r| r.suggested_patch)
                        {
                            overrides = patch.factor_overrides;
                            locks = patch.preserved_locks;
                            lbl = format!("Reviewed ({})", patch.label);
                        } else {
                            return Err("No validated review patch found on parent run.".to_string());
                        }
                    }
                    let (child, diff) = Box::pin(branch_stress_run_with_request_id(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        &overrides,
                        &deltas,
                        &locks,
                        args.get("complete_unspecified")
                            .and_then(Value::as_bool)
                            .unwrap_or(parent.completion_enabled.unwrap_or(false)),
                        lbl,
                        AnalysisOperationKind::Branch,
                        lang,
                        args.get("request_id").and_then(Value::as_str),
                    ))
                    .await
                    .map_err(crate::mcp::api_error_text)?;
                    let cmp = compare_analysis_runs_impl(&[parent, child.clone()], None, lang)
                        .map_err(crate::mcp::api_error_text)?;
                    let open_url = format!("{public_origin}{}", cmp.chart.deep_link_path);
                    let text = format!(
                        "Branched `{}` from parent:\n\n{}\n{}",
                        child.run_id,
                        cmp.summary_markdown,
                        format_chart_markdown_table(&cmp.chart, &open_url)
                    );
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "branch",
                            "analysis_id": child.analysis_id,
                            "run_id": child.run_id,
                            "parent_run_id": child.parent_run_id,
                            "assumption_diff": diff,
                            "comparison": cmp.runs,
                            "deep_link_url": open_url,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: Some(json!({
                            "chart_spec": cmp.chart,
                            "open_in_nami_url": open_url,
                        })),
                    })
                }
                "heatmap" => {
                    let xf = args.get("x_factor").and_then(Value::as_str).unwrap_or("USDJPY");
                    let yf = args.get("y_factor").and_then(Value::as_str).unwrap_or("SPY");
                    let parse_rng = |k: &str, def: (f64, f64, f64)| -> (f64, f64, f64) {
                        args.get(k)
                            .and_then(Value::as_array)
                            .and_then(|a| {
                                if a.len() == 3 {
                                    Some((a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?))
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(def)
                    };
                    let (child, chart) = Box::pin(generate_sensitivity_heatmap_run(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        xf,
                        parse_rng("x_range_pct", default_heatmap_range(xf)),
                        yf,
                        parse_rng("y_range_pct", default_heatmap_range(yf)),
                        lang,
                    ))
                    .await
                    .map_err(crate::mcp::api_error_text)?;
                    let open_url = format!("{public_origin}{}", chart.deep_link_path);
                    let text = format_chart_markdown_table(&chart, &open_url);
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "branch",
                            "analysis_id": child.analysis_id,
                            "run_id": child.run_id,
                            "chart_id": chart.chart_id,
                            "chart_tables": [chart_table(&chart)],
                            "heatmap_cells_count": chart.heatmap.as_ref().map(|h| h.cells.len()).unwrap_or(0),
                            "worst_cell_explanation": chart.heatmap.as_ref().map(|h| h.worst_cell_explanation.clone()),
                            "deep_link_url": open_url,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: Some(json!({
                            "chart_spec": chart,
                            "open_in_nami_url": open_url,
                        })),
                    })
                }
                "review_and_rerun" => {
                    if let Some(req_ctx) = ctx {
                        state
                            .check_llm_limit(req_ctx)
                            .map_err(|e| {
                                format!(
                                    "{:?}: {}",
                                    e.status,
                                    e.body["detail"].as_str().unwrap_or("Rate limit exceeded.")
                                )
                            })?;
                    }
                    let locks: Vec<String> = args
                        .get("locked_factors")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let req_ccy = args
                        .get("reporting_currency")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| Some(parent.reporting_currency.clone()));
                    let (rev, child_opt, cmp_opt) = Box::pin(execute_review_and_rerun(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        args.get("focus_note").and_then(Value::as_str),
                        &locks,
                        args.get("allow_search")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        args.get("max_approved_cost_usd").and_then(Value::as_f64),
                        req_ccy.as_deref(),
                        lang,
                    ))
                    .await
                    .map_err(crate::mcp::api_error_text)?;
                    state.remember_run_review(&parent.run_id, rev.clone());
                    if let Some(ref ch) = child_opt {
                        if let Some(ref c) = cmp_opt {
                            if let Some(ref pv) = c.persisted_view {
                                let pv_clone = pv.clone();
                                let _ = mutate_thread_atomic(
                                    state,
                                    DEFAULT_ANALYSIS_OWNER,
                                    &ch.analysis_id,
                                    |th| {
                                        upsert_thread_comparison(th, pv_clone.clone());
                                    },
                                )
                                .await
                                .map_err(crate::mcp::api_error_text)?;
                            }
                        }
                    }
                    let mut text = format_review_markdown(&rev, lang);
                    let meta = cmp_opt.as_ref().map(|c| {
                        let u = format!("{public_origin}{}", c.chart.deep_link_path);
                        text.push_str("\n\n");
                        text.push_str(&c.summary_markdown);
                        text.push('\n');
                        text.push_str(&format_chart_markdown_table(&c.chart, &u));
                        json!({
                            "chart_spec": c.chart,
                            "comparison": c,
                            "open_in_nami_url": u
                        })
                    });
                    let cmp_structured = cmp_opt.as_ref().map(|c| {
                        let u = format!("{public_origin}{}", c.chart.deep_link_path);
                        compact_comparison_structured(c, &u)
                    });
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "review_and_rerun",
                            "actual_cost_usd": rev.actual_cost_usd,
                            "review": rev,
                            "child_run_id": child_opt.as_ref().map(|c| c.run_id.clone()),
                            "comparison": cmp_structured,
                        }),
                        meta,
                    })
                }
                "complete_matrix_cell" => {
                    let port_id = args
                        .get("portfolio_source_run_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            "complete_matrix_cell requires 'portfolio_source_run_id' alongside shock parent 'run_id'."
                                .to_string()
                        })?;
                    let port_source =
                        get_cached_analysis_run(state, DEFAULT_ANALYSIS_OWNER, port_id)
                            .await
                            .map_err(crate::mcp::api_error_text)?
                            .ok_or_else(|| {
                                format!("Portfolio source run '{port_id}' not found.")
                            })?;
                    let req_id = args.get("request_id").and_then(Value::as_str);
                    let lbl = args
                        .get("branch_label")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let completed = Box::pin(complete_matrix_cell_run(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        &port_source,
                        req_id,
                        lbl,
                        lang,
                    ))
                    .await
                    .map_err(crate::mcp::api_error_text)?;
                    let child = *completed.child;
                    let mut all_for_cmp = vec![parent.clone(), port_source.clone(), child.clone()];
                    let req_ccy = args
                        .get("reporting_currency")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let target_cmp_id = args
                        .get("comparison_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let mut existing_pv_for_cmp = None;
                    if let Ok(Some(th)) = state
                        .store
                        .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, &child.analysis_id)
                        .await
                    {
                        let matched_pv = target_cmp_id
                            .as_deref()
                            .and_then(|cid| th.comparisons.iter().find(|c| c.comparison_id == cid))
                            .or_else(|| {
                                th.comparisons.iter().rev().find(|c| {
                                    c.run_ids.contains(&parent.run_id)
                                        && c.run_ids.contains(&port_source.run_id)
                                })
                            })
                            .cloned();
                        if let Some(pv) = matched_pv {
                            let ids = if pv.run_ids.len() >= 2 {
                                pv.run_ids.clone()
                            } else {
                                vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                            };
                            let mut expanded =
                                load_thread_runs(state, DEFAULT_ANALYSIS_OWNER, &ids).await;
                            if !expanded.iter().any(|r| r.run_id == child.run_id)
                                && expanded.len() < 6
                            {
                                expanded.push(child.clone());
                            }
                            if expanded.len() >= 3 {
                                all_for_cmp = expanded;
                            }
                            existing_pv_for_cmp = Some(pv);
                        }
                    }
                    let cmp = compare_analysis_set_with_options(
                        &all_for_cmp,
                        None,
                        None,
                        &CompareRequestOptions {
                            display_currency: req_ccy.or_else(|| {
                                existing_pv_for_cmp
                                    .as_ref()
                                    .map(|p| p.reporting_currency.clone())
                            }),
                            comparison_mode: Some("matrix".to_string()),
                            ..options_from_saved_view(existing_pv_for_cmp.as_ref(), lang)
                        },
                    )
                    .map_err(crate::mcp::api_error_text)?;
                    if let Some(ref pv) = cmp.persisted_view {
                        let pv_clone = pv.clone();
                        let _ = mutate_thread_atomic(
                            state,
                            DEFAULT_ANALYSIS_OWNER,
                            &cmp.analysis_id,
                            |th| {
                                upsert_thread_comparison(th, pv_clone.clone());
                            },
                        )
                        .await
                        .map_err(crate::mcp::api_error_text)?;
                    }
                    let specs = comparison_chart_specs(&cmp, false);
                    let primary_spec = specs[0].clone();
                    let open_url = format!(
                        "{public_origin}{}",
                        cmp.deep_link_path
                            .as_deref()
                            .unwrap_or(&primary_spec.deep_link_path)
                    );
                    let text = format!(
                        "{} `{}` (preserved locks: {}):\n\n{}\n{}",
                        if completed.idempotent_hit {
                            "Reused existing matching run"
                        } else {
                            "Created missing matched case"
                        },
                        child.run_id,
                        if child.locked_factors.is_empty() {
                            "none".to_string()
                        } else {
                            child.locked_factors.join(", ")
                        },
                        cmp.summary_markdown,
                        format_chart_markdown_table(&primary_spec, &open_url)
                    );
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "branch",
                            "idempotent_hit": completed.idempotent_hit,
                            "analysis_id": child.analysis_id,
                            "run_id": child.run_id,
                            "parent_run_id": child.parent_run_id,
                            "assumption_diff": completed.diff,
                            "comparison": compact_comparison_structured(&cmp, &open_url),
                            "deep_link_url": open_url,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: Some(json!({
                            "chart_spec": primary_spec,
                            "chart_specs": specs,
                            "comparison": cmp,
                            "open_in_nami_url": open_url,
                        })),
                    })
                }
                "branch_from_cell" => {
                    let sel_ctx = parse_optional_selection_context(args)?;
                    let ri = args
                        .get("row_idx")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .or_else(|| sel_ctx.as_ref().and_then(|s| s.row_idx))
                        .ok_or_else(|| "branch_from_cell requires integer 'row_idx'.".to_string())?;
                    let ci = args
                        .get("col_idx")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .or_else(|| sel_ctx.as_ref().and_then(|s| s.col_idx))
                        .ok_or_else(|| "branch_from_cell requires integer 'col_idx'.".to_string())?;
                    let unlocks: Vec<String> = args
                        .get("scoped_unlock_factors")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let req_id = args.get("request_id").and_then(Value::as_str);
                    match Box::pin(branch_from_heatmap_cell(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        ri,
                        ci,
                        &unlocks,
                        req_id,
                        lang,
                    ))
                    .await
                    .map_err(crate::mcp::api_error_text)?
                    {
                        BranchCellOutcome::Branched {
                            child,
                            diff,
                            idempotent_hit,
                        } => {
                            let child = *child;
                            let cmp =
                                compare_analysis_runs_impl(&[parent, child.clone()], None, lang)
                                    .map_err(crate::mcp::api_error_text)?;
                            let open_url = format!("{public_origin}{}", cmp.chart.deep_link_path);
                            Ok(AnalysisMcpOutcome {
                                text: format!(
                                    "{} `{}` from cell ({ri}, {ci}):\n\n{}\n{}",
                                    if idempotent_hit {
                                        "Returned existing idempotent branch"
                                    } else {
                                        "Branched"
                                    },
                                    child.run_id,
                                    cmp.summary_markdown,
                                    format_chart_markdown_table(&cmp.chart, &open_url)
                                ),
                                structured: json!({
                                    "operation_kind": "branch",
                                    "idempotent_hit": idempotent_hit,
                                    "analysis_id": child.analysis_id,
                                    "run_id": child.run_id,
                                    "parent_run_id": child.parent_run_id,
                                    "assumption_diff": diff,
                                    "comparison": cmp.runs,
                                    "deep_link_url": open_url,
                                    "actual_cost_usd": 0.0,
                                }),
                                meta: Some(json!({
                                    "chart_spec": cmp.chart,
                                    "open_in_nami_url": open_url,
                                })),
                            })
                        }
                        BranchCellOutcome::LockedAxes { locked_axes, cell } => {
                            Ok(AnalysisMcpOutcome {
                                text: format!(
                                    "Branching from cell ({ri}, {ci}) requires an explicit scoped_unlock_factors override for locked axis: {}.",
                                    locked_axes.join(", ")
                                ),
                                structured: json!({
                                    "operation_kind": "explain_or_visualize",
                                    "requires_scoped_unlock": true,
                                    "locked_axes_blocked": locked_axes,
                                    "cell": cell,
                                    "actual_cost_usd": 0.0,
                                }),
                                meta: None,
                            })
                        }
                    }
                }
                "refresh" => {
                    let (refreshed, diff) =
                        refresh_analysis_run(state, DEFAULT_ANALYSIS_OWNER, &parent, lang)
                            .await
                            .map_err(crate::mcp::api_error_text)?;
                    Ok(AnalysisMcpOutcome {
                        text: describe_refresh(&parent, &refreshed, lang),
                        structured: json!({
                            "operation_kind": "refresh",
                            "run_id": refreshed.run_id,
                            "parent_run_id": refreshed.parent_run_id,
                            "warnings": refreshed.warnings,
                            "assumption_diff": diff,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: None,
                    })
                }
                other => Err(format!(
                    "Unsupported rerun mode '{other}'. Valid modes: replay, branch, branch_from_cell, complete_matrix_cell, test_size_across_markets, heatmap, review_and_rerun, refresh."
                )),
            }
        })
        .await,

        "get_analysis" => Box::pin(async {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("get");
            if action == "diagnostics" {
                let advertised_defs = crate::mcp::advertised_tool_definitions_for_mode(
                    &state.config,
                    state.config.mcp_tool_mode,
                );
                let catalog = crate::mcp_gateway::catalog(&state.config);
                let catalog_ops = catalog.names.len();
                let live_count = advertised_defs.len();
                let schema_fp = catalog.fingerprint(state.config.mcp_tool_mode);
                let build_rev = std::env::var("K_REVISION")
                    .or_else(|_| std::env::var("NAMI_BUILD_SHA"))
                    .unwrap_or_else(|_| "local-dev".to_string());
                let mut tool_schemas = serde_json::Map::new();
                for def in interactive_analysis_tool_definitions() {
                    if let Some(name) = def.get("name").and_then(Value::as_str) {
                        let mut params: Vec<String> = def
                            .get("inputSchema")
                            .and_then(|s| s.get("properties"))
                            .and_then(Value::as_object)
                            .map(|m| m.keys().cloned().collect())
                            .unwrap_or_default();
                        params.sort();
                        let modes: Vec<String> = def
                            .get("inputSchema")
                            .and_then(|s| s.get("properties"))
                            .and_then(|p| p.get("mode"))
                            .and_then(|m| m.get("enum"))
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        tool_schemas.insert(
                            name.to_string(),
                            json!({
                                "parameters": params,
                                "modes": modes,
                            }),
                        );
                    }
                }
                let mut caps = serde_json::Map::new();
                for key in [
                    "typed_selection_context",
                    "legacy_selected_cell_compat",
                    "branch_from_cell",
                    "complete_matrix_cell",
                    "matched_2x2_matrix",
                    "generalized_rxc_matrix",
                    "threshold_evaluation",
                    "limit_delta_persistence",
                    "feasible_position_sizing",
                    "multi_market_size_test",
                    "immutable_preview_binding",
                    "account_aware_quantity_sizing",
                    "explicit_fee_accounting",
                    "disconnected_feasible_sets",
                    "strict_step_grid_validation",
                    "full_universe_max_regret",
                    "predicted_vs_actual_verification",
                    "honest_verification_status",
                    "after_fee_objective_scoring",
                    "missing_fee_fail_closed",
                    "valuation_positions_mark_resolution",
                    "mark_mismatch_blocking",
                    "account_level_funding_check",
                    "lcm_step_lot_intersection",
                    "durable_preview_recovery",
                    "reloaded_child_account_inventory",
                    "tab_isolated_previews",
                    "borderline_sub_cent_precision",
                    "settings_version_conflict_409",
                    "portfolio_max_regret",
                    "honest_replay_verification",
                    "request_id_conflict_409",
                    "atomic_thread_membership",
                    "lookahead_free_factor_cutoff",
                    "legacy_client_fallback",
                    "multi_case_ranking",
                    "role_aware_currency_nl",
                    "full_exit_economic_attribution",
                    "comparison_bridge",
                    "ordered_self_and_swap_compare",
                    "multi_view_charts",
                    "nine_currency_dated_fx",
                    "cash_usd_hypothetical",
                    "quote_first_review",
                    "search_and_execute_gateway",
                    "monte_carlo_engine",
                ] {
                    caps.insert(key.to_string(), Value::Bool(true));
                }
                let diag = json!({
                    "catalog_version": ANALYSIS_CATALOG_VERSION,
                    "engine_version": nami_core::NAMI_ENGINE_VERSION,
                    "build_revision": build_rev,
                    "resource_version": ANALYSIS_WIDGET_RESOURCE_VERSION,
                    "mcp_tool_mode": state.config.mcp_tool_mode.as_str(),
                    "schema_fingerprint": schema_fp,
                    "interactive_analysis_enabled": state.config.interactive_analysis_enabled,
                    "predictive_stress_enabled": state.config.predictive_stress_enabled,
                    "personal_wealth_enabled": state.config.personal_wealth_enabled,
                    "advertised_tool_count": live_count.max(total_advertised_tools),
                    "catalog_operation_count": catalog_ops,
                    "mcp_app_resource_uri": MCP_APP_CHART_URI,
                    "mcp_app_mime_type": MCP_APP_MIME_TYPE,
                    "interactive_tool_schemas": tool_schemas,
                    "capabilities": Value::Object(caps),
                });
                return Ok(AnalysisMcpOutcome {
                    text: format!(
                        "MCP Catalog Diagnostics: version `{ANALYSIS_CATALOG_VERSION}`, engine `{}`, build `{build_rev}`, resource `{ANALYSIS_WIDGET_RESOURCE_VERSION}`, `{live_count}` advertised tools, schema `{schema_fp}`, MCP Apps chart resource `{MCP_APP_CHART_URI}` ready.",
                        nami_core::NAMI_ENGINE_VERSION
                    ),
                    structured: diag,
                    meta: None,
                });
            }
            if let Some(rid) = args.get("run_id").and_then(Value::as_str) {
                let mut run = state
                    .store
                    .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Analysis run '{rid}' not found."))?;
                for rev in state.get_run_reviews(&run.run_id) {
                    if !run.reviews.iter().any(|x| x.review_id == rev.review_id) {
                        run.reviews.push(rev);
                    }
                }
                let open_url = format!(
                    "{public_origin}/?analysis={}&run={}",
                    run.analysis_id, run.run_id
                );
                return Ok(AnalysisMcpOutcome {
                    text: format!(
                        "Analysis run `{}` (**{}**, `{}`) on **{}** ({}). [Open in Nami]({open_url})",
                        run.run_id,
                        run.branch_label,
                        run.analysis_id,
                        run.scope_label,
                        run.reporting_currency
                    ),
                    structured: serde_json::to_value(&run).unwrap_or(Value::Null),
                    meta: None,
                });
            }
            if let Some(aid) = args.get("analysis_id").and_then(Value::as_str) {
                let (th, runs) =
                    load_reconciled_thread_with_runs(state, DEFAULT_ANALYSIS_OWNER, aid)
                        .await
                        .map_err(crate::mcp::api_error_text)?;
                return Ok(AnalysisMcpOutcome {
                    text: format!(
                        "Analysis thread `{}` (**{}**, v{}): {} run(s), {} turn(s), active run `{}`.",
                        th.analysis_id,
                        th.title,
                        th.version,
                        runs.len(),
                        th.turns.len(),
                        th.active_run_id
                    ),
                    structured: json!({ "thread": th, "runs": runs }),
                    meta: None,
                });
            }
            let threads = state
                .store
                .list_analysis_threads(DEFAULT_ANALYSIS_OWNER)
                .await
                .map_err(|e| e.to_string())?;
            Ok(AnalysisMcpOutcome {
                text: format!("Found {} saved analysis thread(s).", threads.len()),
                structured: json!({ "threads": threads }),
                meta: None,
            })
        })
        .await,

        "compare_analyses" => Box::pin(async {
            let sel_ctx = parse_optional_selection_context(args)?;
            let cmp_id_arg = args
                .get("comparison_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| sel_ctx.as_ref().and_then(|s| s.comparison_id.clone()));
            let explicit_base = args
                .get("baseline_run_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| sel_ctx.as_ref().and_then(|s| s.baseline_run_id.clone()));
            let explicit_targ = args
                .get("target_run_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| sel_ctx.as_ref().and_then(|s| s.target_run_id.clone()));
            let mut run_ids = Vec::new();
            if let Some(arr) = args.get("run_ids").and_then(Value::as_array) {
                for v in arr {
                    let rid = v
                        .as_str()
                        .ok_or_else(|| "Each entry in 'run_ids' must be a run ID string.".to_string())?;
                    run_ids.push(rid.to_string());
                }
            }
            let threshold_rules = parse_optional_threshold_rules(args)?;
            let threshold_mutation = parse_optional_threshold_mutation(args)?;
            let sizing_request = parse_optional_sizing_request(args)?;
            let group_by_arg = args
                .get("group_by")
                .and_then(Value::as_str)
                .map(str::to_string);
            let persist = args.get("persist").and_then(Value::as_bool).unwrap_or(true);
            let cmp = resolve_comparison_view(
                state,
                DEFAULT_ANALYSIS_OWNER,
                ResolveComparisonInput {
                    comparison_id: cmp_id_arg,
                    analysis_id: args
                        .get("analysis_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    run_ids,
                    baseline_run_id: explicit_base,
                    target_run_id: explicit_targ,
                    reference_run_id: args
                        .get("reference_run_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    reporting_currency: args
                        .get("reporting_currency")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    top_n: args
                        .get("top_n")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize),
                    ranking_mode: args
                        .get("ranking_mode")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    group_by: group_by_arg.clone(),
                    factor_method: args
                        .get("factor_method")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    expand_other: args.get("expand_other").and_then(Value::as_bool),
                    swap: args.get("swap").and_then(Value::as_bool).unwrap_or(false),
                    selected_mark_id: args
                        .get("selected_mark_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| sel_ctx.as_ref().and_then(|s| s.mark_id.clone())),
                    comparison_mode: args
                        .get("comparison_mode")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    sort_metric: args
                        .get("sort_metric")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    asks_why_interaction: args
                        .get("asks_why_interaction")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    threshold_rules,
                    threshold_mutation,
                    sizing_request,
                    expected_settings_version: args
                        .get("expected_settings_version")
                        .and_then(Value::as_u64),
                    client_tab_id: args
                        .get("client_tab_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    preview_id: args
                        .get("preview_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    is_preview: args
                        .get("is_preview")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    language: args
                        .get("language")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    persist,
                },
            )
            .await
            .map_err(crate::mcp::api_error_text)?;
            let prefer_factors = group_by_arg.as_deref() == Some("factor")
                || (group_by_arg.is_none()
                    && cmp
                        .persisted_view
                        .as_ref()
                        .is_some_and(|p| p.active_tab == "factors"));
            let specs = comparison_chart_specs(&cmp, prefer_factors);
            let primary_spec = specs[0].clone();
            let open_url = format!(
                "{public_origin}{}",
                cmp.deep_link_path
                    .as_deref()
                    .unwrap_or(&primary_spec.deep_link_path)
            );
            let mut text = cmp.summary_markdown.clone();
            for sp in &specs {
                text.push_str("\n\n");
                text.push_str(&format_chart_markdown_table(sp, &open_url));
            }
            let structured = compact_comparison_structured(&cmp, &open_url);
            Ok(AnalysisMcpOutcome {
                text,
                structured,
                meta: Some(json!({
                    "chart_spec": primary_spec,
                    "chart_specs": specs,
                    "comparison": cmp,
                    "open_in_nami_url": open_url,
                })),
            })
        })
        .await,

        other => Err(format!("Unknown interactive analysis tool '{other}'.")),
    }
}
