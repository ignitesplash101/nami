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
    AnalysisChartSpec, AnalysisChartType, AnalysisOperationKind, SelectionContext,
    ANALYSIS_CATALOG_VERSION,
};
use nami_core::security::{SCOPE_ANALYTICS_RUN, SCOPE_PORTFOLIO_READ};
use nami_core::wealth::UnifiedPortfolioSelector;
use nami_llm::{
    build_redacted_review_context, estimate_review_cost, execute_gemini_assumption_review,
    run_deterministic_diagnostics, ExecuteReviewRequest,
};

use crate::analysis_service::{
    ask_analysis, branch_from_heatmap_cell, branch_stress_run, build_chart_spec_for_run,
    compare_analysis_runs_impl, create_analysis_run, execute_review_and_rerun,
    format_deterministic_diagnostics_markdown, format_review_markdown,
    generate_sensitivity_heatmap_run, get_cached_analysis_run, load_thread_runs,
    refresh_analysis_run, replay_analysis_run, AskAnalysisInput, BranchCellOutcome,
    CreateAnalysisRunInput, DEFAULT_ANALYSIS_OWNER,
};
use crate::errors::ApiError;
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
        "description": "Self-contained interactive SVG chart widget for Nami P&L waterfalls, risk-vs-capital scatter, matched-scale branch comparisons, and two-factor sensitivity heatmaps.",
        "mimeType": MCP_APP_MIME_TYPE,
        "_meta": {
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
            "openai/widgetDescription": "Interactive SVG portfolio chart renderer for Nami stress waterfalls, risk-vs-capital scatter, branch comparisons, and two-factor sensitivity heatmaps."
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
                }
            }
        }]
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
            "spec_version": { "type": "string" },
            "chart_type": { "type": "string" },
            "title": { "type": "string" },
            "subtitle": { "type": "string" },
            "reporting_currency": { "type": "string" },
            "deep_link_url": { "type": "string" }
        },
        "required": ["analysis_id", "run_id", "chart_id", "spec_version", "chart_type", "title", "reporting_currency"]
    });

    let ui_tool_meta = |invoking: &str, invoked: &str| {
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
    };

    vec![
        json!({
            "name": "ask_analysis",
            "title": "Ask Nami Interactive Analysis",
            "description": "Ask open-ended English or Japanese questions about a pinned portfolio analysis run or chart mark, switch presentation currency without changing holdings, branch factor shocks in exact native units (log-return for USDJPY, decimal yield change for TNX), generate a two-factor sensitivity heatmap, diagnose 10% turnover infeasibility, or trigger a bounded Gemini assumption review.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Natural-language question or instruction in English or Japanese." },
                    "analysis_id": { "type": "string", "description": "Existing durable analysis thread ID (an_...)." },
                    "run_id": { "type": "string", "description": "Explicit parent analysis run ID (anrun_...)." },
                    "expected_thread_version": { "type": "integer", "description": "Optional optimistic concurrency thread version." },
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "dynamic_group_id": { "type": "string" },
                    "portfolio_holdings": { "type": "object", "additionalProperties": { "type": "number" } },
                    "portfolio_name": { "type": "string" },
                    "portfolio_nav": { "type": "number" },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
                    "as_of_date": { "type": "string" },
                    "selected_id": { "type": "string", "description": "Selected holding/bar ID from chart interaction." },
                    "selected_cell": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                    "selection_context": {
                        "type": "object",
                        "description": "Typed chart selection context resolved server-side (never alters financial inputs on explain).",
                        "properties": {
                            "analysis_id": { "type": "string" },
                            "run_id": { "type": "string" },
                            "chart_id": { "type": "string" },
                            "chart_version": { "type": "integer" },
                            "mark_type": { "type": "string" },
                            "mark_id": { "type": "string" },
                            "row_idx": { "type": "integer" },
                            "col_idx": { "type": "integer" }
                        }
                    },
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
            "description": "Render an interactive versioned chart widget (P&L waterfall, risk-vs-capital scatter, matched-scale branch comparison, two-factor sensitivity heatmap, loss distribution, risk-vs-turnover frontier, allocation/liquidity, or NAV/drawdown) directly inside MCP Apps hosts and Nami Web with full PNG/CSV export and accessible table fallback. Zero AI cost.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Durable analysis run ID (anrun_...)." },
                    "analysis_id": { "type": "string", "description": "Durable analysis thread ID (an_...)." },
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
                    "top_n": { "type": "integer", "minimum": 2, "maximum": 20 },
                    "group_by": { "type": "string", "enum": ["holding", "factor", "account"], "default": "holding" },
                    "selected_id": { "type": "string" },
                    "compare_run_ids": { "type": "array", "items": { "type": "string" } },
                    "language": { "type": "string", "enum": ["en", "ja"], "default": "en" },
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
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
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "mode": { "type": "string", "enum": ["deterministic", "estimate", "gemini"], "default": "estimate" },
                    "focus_note": { "type": "string" },
                    "locked_factors": { "type": "array", "items": { "type": "string" } },
                    "allow_search": { "type": "boolean", "default": false },
                    "max_approved_cost_usd": { "type": "number" }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "rerun_analysis",
            "title": "Replay, Branch, Heatmap, Check-and-Rerun, or Refresh",
            "description": "Strictly separated run operations: 'replay' ($0 identical pinned inputs/seed), 'branch' (new immutable child run from validated overrides/deltas or latest Gemini patch), 'heatmap' (exact <=7x7 two-factor sensitivity grid), 'review_and_rerun' (1 bounded Gemini review + 1 engine rerun keeping locks & original date), or 'refresh' (explicit latest-price update with date diff).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "mode": { "type": "string", "enum": ["replay", "branch", "branch_from_cell", "heatmap", "review_and_rerun", "refresh"] },
                    "factor_overrides": { "type": "object", "additionalProperties": { "type": "number" } },
                    "factor_deltas": { "type": "object", "additionalProperties": { "type": "number" } },
                    "locked_factors": { "type": "array", "items": { "type": "string" } },
                    "scoped_unlock_factors": { "type": "array", "items": { "type": "string" } },
                    "request_id": { "type": "string" },
                    "row_idx": { "type": "integer" },
                    "col_idx": { "type": "integer" },
                    "complete_unspecified": { "type": "boolean", "default": false },
                    "apply_latest_review_patch": { "type": "boolean", "default": false },
                    "branch_label": { "type": "string" },
                    "x_factor": { "type": "string" },
                    "x_range_pct": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "y_factor": { "type": "string" },
                    "y_range_pct": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "focus_note": { "type": "string" },
                    "allow_search": { "type": "boolean", "default": false },
                    "max_approved_cost_usd": { "type": "number" },
                    "language": { "type": "string", "enum": ["en", "ja"], "default": "en" }
                },
                "required": ["run_id", "mode"]
            },
            "_meta": ui_tool_meta("Running quantitative engine...", "Updated analysis ready")
        }),
        json!({
            "name": "get_analysis",
            "title": "Get Analysis Run, Thread, or Catalog Diagnostics",
            "description": "Retrieve a durable immutable analysis run, cross-client thread history, list recent analyses, or inspect MCP catalog compatibility diagnostics (action='diagnostics'). Zero AI cost.",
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
            "title": "Compare Analysis Branches Side by Side",
            "description": "Compare 2 to 4 immutable analysis runs side by side on matched scales with reporting currency losses, percentage losses, percentage-point deltas, driver differences, and an interactive comparison chart. Zero AI cost.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_ids": { "type": "array", "items": { "type": "string" }, "minItems": 2, "maxItems": 4 },
                    "analysis_id": { "type": "string" },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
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

fn selector_from_args(args: &Value) -> Option<UnifiedPortfolioSelector> {
    let pid = args
        .get("portfolio_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let gid = args
        .get("group_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let dgid = args
        .get("dynamic_group_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if pid.is_none() && gid.is_none() && dgid.is_none() {
        return None;
    }
    let as_of = args
        .get("as_of_date")
        .and_then(Value::as_str)
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
    Some(UnifiedPortfolioSelector {
        portfolio_id: pid,
        group_id: gid,
        dynamic_group_id: dgid,
        reporting_currency: args
            .get("reporting_currency")
            .and_then(Value::as_str)
            .map(str::to_string),
        as_of_date: as_of,
        include_proxies: true,
        ..Default::default()
    })
}

fn map_api_err(e: ApiError) -> String {
    format!("{:?}", e)
}

/// Execute any of the 6 cohesive interactive analysis MCP tools.
pub async fn dispatch_interactive_analysis_tool(
    state: &AppState,
    public_origin: &str,
    tool_name: &str,
    args: &Value,
    total_advertised_tools: usize,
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
            let selected_cell = args
                .get("selected_cell")
                .and_then(Value::as_array)
                .and_then(|a| {
                    if a.len() == 2 {
                        Some((a[0].as_u64()? as usize, a[1].as_u64()? as usize))
                    } else {
                        None
                    }
                });
            let as_of_date = args
                .get("as_of_date")
                .and_then(Value::as_str)
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            let selection_context: Option<SelectionContext> = args
                .get("selection_context")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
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
                    expected_thread_version: args
                        .get("expected_thread_version")
                        .and_then(Value::as_u64),
                    selector: selector_from_args(args),
                    portfolio_holdings,
                    portfolio_name: args
                        .get("portfolio_name")
                        .and_then(Value::as_str)
                        .map(str::to_string),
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
            .map_err(map_api_err)?;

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
            let structured = json!({
                "analysis_id": resp.analysis_id,
                "run_id": resp.run_id,
                "parent_run_id": resp.parent_run_id,
                "chart_id": resp.chart_id,
                "chart_ids": resp.charts.iter().map(|c| &c.chart_id).collect::<Vec<_>>(),
                "chart_types": resp.charts.iter().map(|c| &c.chart_type).collect::<Vec<_>>(),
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
            let lang = args.get("language").and_then(Value::as_str).unwrap_or("en");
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
                    .map_err(map_api_err)?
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
                    .map_err(map_api_err)?
                    .ok_or_else(|| format!("Active run '{}' not found.", th.active_run_id))?
            } else {
                create_analysis_run(
                    state,
                    DEFAULT_ANALYSIS_OWNER,
                    CreateAnalysisRunInput {
                        selector: selector_from_args(args),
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
                .map_err(map_api_err)?
            };

            let mut compared = Vec::new();
            if let Some(arr) = args.get("compare_run_ids").and_then(Value::as_array) {
                for v in arr {
                    if let Some(cid) = v.as_str() {
                        if let Ok(Some(r)) = state
                            .store
                            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, cid)
                            .await
                        {
                            compared.push(r);
                        }
                    }
                }
            }
            let spec = build_chart_spec_for_run(
                &run,
                ctype,
                args.get("reporting_currency").and_then(Value::as_str),
                args.get("top_n")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
                args.get("group_by").and_then(Value::as_str),
                args.get("selected_id").and_then(Value::as_str),
                lang,
                &compared,
            );
            let open_url = format!("{public_origin}{}", spec.deep_link_path);
            let text = format_chart_markdown_table(&spec, &open_url);
            let structured = json!({
                "analysis_id": run.analysis_id,
                "run_id": spec.run_id,
                "chart_id": spec.chart_id,
                "spec_version": spec.spec_version,
                "chart_type": spec.chart_type,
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
            let rctx = build_redacted_review_context(&run, focus, &diags);
            let quote =
                estimate_review_cost(state.store.as_ref(), &state.config, &rctx, allow_search)
                    .await;

            match mode {
                "deterministic" | "estimate" => {
                    let md = format_deterministic_diagnostics_markdown(&diags, &quote, "en");
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "mode": mode,
                            "run_id": run.run_id,
                            "deterministic_diagnostics": diags,
                            "cost_quote": quote,
                        }),
                        meta: None,
                    })
                }
                "gemini" => {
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
                    let md = format_review_markdown(&rev, "en");
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "mode": "gemini",
                            "run_id": run.run_id,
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
            let rid = args
                .get("run_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required 'run_id'.".to_string())?;
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required 'mode'.".to_string())?;
            let lang = args.get("language").and_then(Value::as_str).unwrap_or("en");
            let parent = state
                .store
                .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Analysis run '{rid}' not found."))?;

            match mode {
                "replay" => {
                    let (replayed, md) =
                        replay_analysis_run(state, DEFAULT_ANALYSIS_OWNER, &parent)
                            .await
                            .map_err(map_api_err)?;
                    Ok(AnalysisMcpOutcome {
                        text: md,
                        structured: json!({
                            "operation_kind": "replay",
                            "run_id": replayed.run_id,
                            "input_pin_hash": replayed.input_pin_hash,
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
                    let (child, diff) = Box::pin(branch_stress_run(
                        state,
                        DEFAULT_ANALYSIS_OWNER,
                        &parent,
                        &overrides,
                        &deltas,
                        &locks,
                        args.get("complete_unspecified")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        lbl,
                        AnalysisOperationKind::Branch,
                        lang,
                    ))
                    .await
                    .map_err(map_api_err)?;
                    let cmp = compare_analysis_runs_impl(&[parent, child.clone()], None, lang)
                        .map_err(map_api_err)?;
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
                        parse_rng("x_range_pct", (-10.0, 10.0, 5.0)),
                        yf,
                        parse_rng("y_range_pct", (-20.0, 0.0, 5.0)),
                        lang,
                    ))
                    .await
                    .map_err(map_api_err)?;
                    let open_url = format!("{public_origin}{}", chart.deep_link_path);
                    let text = format_chart_markdown_table(&chart, &open_url);
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "branch",
                            "analysis_id": child.analysis_id,
                            "run_id": child.run_id,
                            "chart_id": chart.chart_id,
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
                        lang,
                    ))
                    .await
                    .map_err(map_api_err)?;
                    state.remember_run_review(&parent.run_id, rev.clone());
                    let mut text = format_review_markdown(&rev, lang);
                    let meta = cmp_opt.as_ref().map(|c| {
                        let u = format!("{public_origin}{}", c.chart.deep_link_path);
                        text.push_str("\n\n");
                        text.push_str(&c.summary_markdown);
                        text.push('\n');
                        text.push_str(&format_chart_markdown_table(&c.chart, &u));
                        json!({ "chart_spec": c.chart, "open_in_nami_url": u })
                    });
                    Ok(AnalysisMcpOutcome {
                        text,
                        structured: json!({
                            "operation_kind": "review_and_rerun",
                            "actual_cost_usd": rev.actual_cost_usd,
                            "review": rev,
                            "child_run_id": child_opt.as_ref().map(|c| c.run_id.clone()),
                            "comparison": cmp_opt.as_ref().map(|c| c.runs.clone()),
                        }),
                        meta,
                    })
                }
                "branch_from_cell" => {
                    let ri = args
                        .get("row_idx")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "branch_from_cell requires integer 'row_idx'.".to_string())?
                        as usize;
                    let ci = args
                        .get("col_idx")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "branch_from_cell requires integer 'col_idx'.".to_string())?
                        as usize;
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
                    .map_err(map_api_err)?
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
                            let cmp =
                                compare_analysis_runs_impl(&[parent, child.clone()], None, lang)
                                    .map_err(map_api_err)?;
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
                            .map_err(map_api_err)?;
                    Ok(AnalysisMcpOutcome {
                        text: format!(
                            "Explicitly refreshed `{}` into new run `{}` (pricing date `{}`).",
                            parent.run_id,
                            refreshed.run_id,
                            refreshed.effective_pricing_date.as_deref().unwrap_or("n/a")
                        ),
                        structured: json!({
                            "operation_kind": "refresh",
                            "run_id": refreshed.run_id,
                            "assumption_diff": diff,
                            "actual_cost_usd": 0.0,
                        }),
                        meta: None,
                    })
                }
                other => Err(format!(
                    "Unsupported rerun mode '{other}'. Valid modes: replay, branch, branch_from_cell, heatmap, review_and_rerun, refresh."
                )),
            }
        })
        .await,

        "get_analysis" => Box::pin(async {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("get");
            if action == "diagnostics" {
                let diag = json!({
                    "catalog_version": ANALYSIS_CATALOG_VERSION,
                    "engine_version": nami_core::NAMI_ENGINE_VERSION,
                    "interactive_analysis_enabled": state.config.interactive_analysis_enabled,
                    "predictive_stress_enabled": state.config.predictive_stress_enabled,
                    "personal_wealth_enabled": state.config.personal_wealth_enabled,
                    "advertised_tool_count": total_advertised_tools,
                    "mcp_app_resource_uri": MCP_APP_CHART_URI,
                    "mcp_app_mime_type": MCP_APP_MIME_TYPE,
                });
                return Ok(AnalysisMcpOutcome {
                    text: format!(
                        "MCP Catalog Diagnostics: version `{ANALYSIS_CATALOG_VERSION}`, engine `{}`, `{total_advertised_tools}` advertised tools, MCP Apps chart resource `{MCP_APP_CHART_URI}` ready.",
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
                let th = state
                    .store
                    .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, aid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Analysis thread '{aid}' not found."))?;
                let runs = if !th.run_ids.is_empty() {
                    load_thread_runs(state, DEFAULT_ANALYSIS_OWNER, &th.run_ids).await
                } else {
                    state
                        .store
                        .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
                        .await
                        .map_err(|e| e.to_string())?
                };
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
            let lang = args.get("language").and_then(Value::as_str).unwrap_or("en");
            let mut runs = Vec::new();
            if let Some(arr) = args.get("run_ids").and_then(Value::as_array) {
                for v in arr.iter().take(4) {
                    if let Some(rid) = v.as_str() {
                        if let Some(r) = state
                            .store
                            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, rid)
                            .await
                            .map_err(|e| e.to_string())?
                        {
                            runs.push(r);
                        }
                    }
                }
            } else if let Some(aid) = args.get("analysis_id").and_then(Value::as_str) {
                let mut all = state
                    .store
                    .list_analysis_runs(DEFAULT_ANALYSIS_OWNER, Some(aid))
                    .await
                    .map_err(|e| e.to_string())?;
                all.reverse();
                for r in all.into_iter().take(4) {
                    runs.push(r);
                }
            }
            let cmp = compare_analysis_runs_impl(
                &runs,
                args.get("reporting_currency").and_then(Value::as_str),
                lang,
            )
            .map_err(map_api_err)?;
            let open_url = format!("{public_origin}{}", cmp.chart.deep_link_path);
            let text = format!(
                "{}\n{}",
                cmp.summary_markdown,
                format_chart_markdown_table(&cmp.chart, &open_url)
            );
            Ok(AnalysisMcpOutcome {
                text,
                structured: json!({
                    "analysis_id": cmp.analysis_id,
                    "reporting_currency": cmp.reporting_currency,
                    "runs": cmp.runs,
                    "driver_differences": cmp.driver_differences,
                    "facts": cmp.facts,
                    "deep_link_url": open_url,
                }),
                meta: Some(json!({
                    "chart_spec": cmp.chart,
                    "open_in_nami_url": open_url,
                })),
            })
        })
        .await,

        other => Err(format!("Unknown interactive analysis tool '{other}'.")),
    }
}
