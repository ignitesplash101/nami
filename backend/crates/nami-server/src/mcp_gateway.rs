//! Token-efficient Search + Execute MCP Gateway (`nami_search` & `nami_execute`).
//!
//! # Architecture
//! Instead of flooding an LLM's system prompt with 48–68 verbose JSON schemas (~85–115 KiB)
//! on every turn, `/mcp` in `compact` mode advertises ONLY two ultra-lean tools (~2.5 KiB total,
//! saving >96% of static tool-definition tokens):
//!
//! 1. **`nami_search`** — Zero-cost local BM25-style keyword/category/synonym discovery over the
//!    entire enabled Nami catalog (all operations, resources, and curated multi-step pipeline
//!    recipes). Returns compact ~40-token cards by default and expands full JSON schemas ONLY
//!    when requested (`detail="schema"` or `names=[...]`).
//! 2. **`nami_execute`** — Scope-enforced single-call OR chained multi-step pipeline executor
//!    (up to 8 steps in 1 MCP round-trip) with:
//!    - Server-side `$step_id.path.to[0].field` JSON value & string-template interpolation
//!    - Intermediate payload suppression (`"return": false`) so large lookups never hit LLM tokens
//!    - Response projection (`select`, `omit`, `max_items`, `max_bytes`, `mode="summary"|"compact"|"full"`)
//!    - Preflight dry-run (`dry_run: true`) verifying flags, OAuth scopes, step order, and cost
//!    - Paid-AI guard (`allow_paid_steps` required for paid steps inside multi-step pipelines)
//!    - Full MCP Apps `_meta.chart_spec` widget pass-through for interactive analysis & Monte Carlo.
//!
//! Security invariant: EVERY executed step routes through the exact same feature-flag checks,
//! OAuth scope checks (`check_tool_scope`), rate-limit/metering chokepoints, and audit logging
//! as direct `tools/call`. Direct `tools/call` on underlying tools remains active in `compact`
//! mode so embedded MCP Apps widgets and existing connectors continue working seamlessly.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{json, Map, Value};

use crate::context::RequestContext;
use crate::mcp_common::{tool_annotations, tool_err, tool_ok};
use crate::oauth::McpCaller;
use crate::state::AppState;

pub const GATEWAY_SEARCH_TOOL: &str = "nami_search";
pub const GATEWAY_EXECUTE_TOOL: &str = "nami_execute";
pub const MAX_PIPELINE_STEPS: usize = 8;
const DEFAULT_COMPACT_MAX_ITEMS: usize = 25;
const MAX_REF_DEPTH: usize = 16;

pub fn is_gateway_tool(name: &str) -> bool {
    matches!(name, GATEWAY_SEARCH_TOOL | GATEWAY_EXECUTE_TOOL)
}

/// Ultra-lean 2-tool gateway definitions advertised in `compact` mode (~2.5 KiB total vs ~95+ KiB full).
pub fn gateway_tool_definitions(interactive_analysis_enabled: bool) -> Vec<Value> {
    let mut execute_def = json!({
        "name": GATEWAY_EXECUTE_TOOL,
        "description": "Execute any Nami operation (single tool OR up to 8 chained pipeline steps in one round-trip) with server-side $step.path data binding, intermediate suppression (return:false), and token-saving output projection (select/omit/max_items/mode). All OAuth scopes, feature flags, and budget guardrails are enforced per step.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tool": { "type": "string", "description": "Single operation name (from nami_search, e.g. 'run_monte_carlo', 'list_portfolios', 'optimize_portfolio', 'ask_analysis')." },
                "arguments": { "type": "object", "description": "Arguments for the single operation." },
                "steps": {
                    "type": "array",
                    "maxItems": MAX_PIPELINE_STEPS,
                    "description": "Ordered multi-step pipeline (1..8 steps). Reference prior outputs via '$step_id.field[0].sub' or '${step_id.field}'.",
                    "items": {
                        "type": "object",
                        "required": ["tool"],
                        "properties": {
                            "id": { "type": "string", "description": "Step alias used by downstream $id.path references (defaults to 'step1', 'step2', ...)." },
                            "tool": { "type": "string", "description": "Nami operation name." },
                            "arguments": { "type": "object", "description": "Operation arguments; string values may contain '$step.path' references." },
                            "return": { "type": "boolean", "default": true, "description": "Set false to keep intermediate data server-side without spending output tokens." },
                            "select": { "type": "array", "items": { "type": "string" }, "description": "Dot/bracket paths to keep from this step's structured output." },
                            "omit": { "type": "array", "items": { "type": "string" }, "description": "Paths to drop from this step's structured output." },
                            "max_items": { "type": "integer", "minimum": 1, "maximum": 200 }
                        }
                    }
                },
                "output": {
                    "type": "object",
                    "description": "Token-efficiency controls applied to returned payloads.",
                    "properties": {
                        "mode": { "type": "string", "enum": ["summary", "compact", "full"], "default": "compact" },
                        "select": { "type": "array", "items": { "type": "string" }, "description": "Path allowlist for single-tool call." },
                        "omit": { "type": "array", "items": { "type": "string" }, "description": "Path blocklist for single-tool call." },
                        "max_items": { "type": "integer", "minimum": 1, "maximum": 200, "default": 25 },
                        "max_bytes": { "type": "integer", "minimum": 512, "maximum": 200000 },
                        "include_text": { "type": "boolean", "default": true }
                    }
                },
                "dry_run": { "type": "boolean", "default": false, "description": "Validate tools, scopes, feature flags, $ref bindings, and cost without executing." },
                "allow_paid_steps": { "type": "boolean", "default": false, "description": "Required true to permit paid AI tools inside multi-step pipelines." },
                "on_error": { "type": "string", "enum": ["stop", "continue"], "default": "stop" }
            }
        },
        "annotations": tool_annotations("Execute Nami Operation or Pipeline", false, false, false, true),
    });

    if interactive_analysis_enabled {
        if let Some(obj) = execute_def.as_object_mut() {
            obj.insert(
                "_meta".to_string(),
                crate::mcp_analysis::mcp_app_tool_meta(
                    "Running Nami analytics...",
                    "Nami analytics ready",
                ),
            );
        }
    }

    vec![
        json!({
            "name": GATEWAY_SEARCH_TOOL,
            "description": "Discover Nami portfolio, Monte Carlo, risk, stress, optimization, interactive analysis, and wealth operations, workflows, or resources without loading all schemas. Call with a keyword query or category (detail='compact'), then request detail='schema' or exact names=[...] only for the tools you need before calling nami_execute.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords or intent (e.g. 'monte carlo tail risk', 'optimize NISA', 'mtm valuation', 'stress pack', 'why did result change', 'all')." },
                    "category": {
                        "type": "string",
                        "enum": ["all", "portfolios", "valuation", "risk", "monte_carlo", "stress", "optimize", "analysis", "wealth", "search", "workflows", "resources"],
                        "default": "all"
                    },
                    "names": { "type": "array", "items": { "type": "string" }, "description": "Exact operation names to fetch schemas for directly (implies detail='schema' unless detail='full')." },
                    "detail": { "type": "string", "enum": ["compact", "schema", "full"], "default": "compact" },
                    "zero_cost_only": { "type": "boolean", "default": false, "description": "If true, exclude all paid-AI operations." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25, "default": 8 }
                }
            },
            "annotations": tool_annotations("Search Nami Capabilities & Schemas", true, false, true, false),
        }),
        execute_def,
    ]
}

// ---------------------------------------------------------------------------
// Catalog Metadata, Cost Classification, Synonym Expansion & Workflows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CatalogEntry {
    name: String,
    category: &'static str,
    cost: &'static str, // "$0" | "paid_ai" | "$0_or_paid"
    scope: &'static str,
    read_only: bool,
    summary: String,
    required_params: Vec<String>,
    key_params: Vec<String>,
    tags: &'static [&'static str],
    schema: Value,
    annotations: Value,
    example: Value,
}

#[derive(Debug, Clone)]
struct WorkflowRecipe {
    id: &'static str,
    title: &'static str,
    cost: &'static str,
    requires_predictive: bool,
    requires_personal_wealth: bool,
    requires_interactive: bool,
    summary: &'static str,
    tags: &'static [&'static str],
    pipeline: Value,
}

pub fn is_paid_ai_operation(tool_name: &str, args: &Map<String, Value>) -> bool {
    match tool_name {
        "run_stress_scenario" => args
            .get("execution_mode")
            .and_then(Value::as_str)
            .is_none_or(|m| !m.eq_ignore_ascii_case("deterministic_preset")),
        "run_horizon_scenario" => true,
        "adjust_scenario_shocks" => args
            .get("adjustment_text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()),
        "refresh_predictive_stress_scenarios" => !args
            .get("use_fallback_no_ai")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "review_analysis" => args
            .get("mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("gemini")),
        "rerun_analysis" => args
            .get("mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("review_and_rerun")),
        "ask_analysis" => args
            .get("allow_paid_review")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

fn classify_tool_meta(name: &str) -> (&'static str, &'static str, &'static [&'static str]) {
    match name {
        "run_monte_carlo" => (
            "monte_carlo",
            "$0",
            &[
                "monte",
                "carlo",
                "mc",
                "simulation",
                "simulate",
                "var",
                "cvar",
                "es",
                "drawdown",
                "paths",
                "student",
                "gaussian",
                "bootstrap",
                "regime",
                "ruin",
                "depletion",
                "withdrawal",
                "dca",
                "cagr",
                "fan",
                "crn",
                "compare",
            ],
        ),
        "list_portfolios"
        | "get_portfolio"
        | "create_portfolio"
        | "update_portfolio"
        | "delete_portfolio"
        | "save_portfolio_snapshot"
        | "manage_positions"
        | "manage_portfolio_groups"
        | "manage_tags"
        | "manage_instruments"
        | "manage_transactions"
        | "reconcile_portfolio_data" => (
            "portfolios",
            "$0",
            &[
                "portfolio",
                "holdings",
                "positions",
                "accounts",
                "group",
                "tags",
                "proxy",
                "transactions",
                "import",
                "reconcile",
                "csv",
                "snapshot",
                "crud",
            ],
        ),
        "get_mtm_valuation"
        | "analyze_by_tags"
        | "get_performance_analytics"
        | "generate_portfolio_report" => (
            "valuation",
            "$0",
            &[
                "mtm",
                "valuation",
                "nav",
                "fx",
                "currency",
                "jpy",
                "sgd",
                "usd",
                "pnl",
                "daily",
                "performance",
                "twr",
                "mwr",
                "xirr",
                "sharpe",
                "report",
                "balance",
            ],
        ),
        "get_risk_analytics"
        | "run_reverse_stress_test"
        | "profile_portfolio"
        | "complete_factor_shocks"
        | "compute_horizon_path"
        | "simulate_what_if" => (
            "risk",
            "$0",
            &[
                "risk",
                "beta",
                "factor",
                "exposure",
                "euler",
                "mctr",
                "cctr",
                "correlation",
                "var",
                "es",
                "reverse",
                "stress",
                "whatif",
                "horizon",
                "mahalanobis",
                "shock",
            ],
        ),
        "run_stress_pack"
        | "replay_historical_events"
        | "list_saved_scenarios"
        | "get_saved_scenario" => (
            "stress",
            "$0",
            &[
                "stress",
                "pack",
                "replay",
                "historical",
                "crisis",
                "crash",
                "events",
                "covid",
                "inflation",
                "tariff",
                "rates",
                "saved",
            ],
        ),
        "run_stress_scenario" | "adjust_scenario_shocks" => (
            "stress",
            "$0_or_paid",
            &[
                "stress",
                "scenario",
                "llm",
                "gemini",
                "grounded",
                "shocks",
                "shapley",
                "narrative",
                "adjust",
                "preset",
            ],
        ),
        "run_horizon_scenario" => (
            "stress",
            "paid_ai",
            &[
                "horizon",
                "trajectory",
                "multi",
                "macro",
                "llm",
                "gemini",
                "1y",
                "3y",
            ],
        ),
        "optimize_portfolio" | "manage_optimizations" => (
            "optimize",
            "$0",
            &[
                "optimize",
                "optimizer",
                "rebalance",
                "hedge",
                "frontier",
                "sharpe",
                "parity",
                "min_volatility",
                "stress_hardened",
                "nisa",
                "lots",
                "trades",
                "drift",
            ],
        ),
        "predictive_stress_read"
        | "run_predictive_stress_baseline"
        | "replay_predictive_stress"
        | "record_predictive_stress_outcome" => (
            "monte_carlo",
            "$0",
            &[
                "predictive",
                "fhs",
                "var",
                "es",
                "tail",
                "1w",
                "monte",
                "carlo",
                "forecast",
                "baseline",
                "replay",
            ],
        ),
        "refresh_predictive_stress_scenarios" => (
            "monte_carlo",
            "$0_or_paid",
            &[
                "predictive",
                "refresh",
                "macro",
                "scenarios",
                "gemini",
                "fallback",
            ],
        ),
        "ask_analysis" | "review_analysis" | "rerun_analysis" => (
            "analysis",
            "$0_or_paid",
            &[
                "ask",
                "analysis",
                "interactive",
                "chart",
                "heatmap",
                "waterfall",
                "sizing",
                "limits",
                "branch",
                "explain",
                "change",
                "review",
            ],
        ),
        "visualize_analysis" | "get_analysis" | "compare_analyses" => (
            "analysis",
            "$0",
            &[
                "chart",
                "plot",
                "visualize",
                "widget",
                "compare",
                "bridge",
                "matrix",
                "sizing",
                "tradeoff",
                "diagnostics",
                "thread",
            ],
        ),
        "search" | "fetch" | "list_factors_and_samples" => (
            "search",
            "$0",
            &[
                "search", "fetch", "factors", "samples", "events", "lookup", "find",
            ],
        ),
        _ => (
            "wealth",
            "$0",
            &[
                "wealth",
                "net_worth",
                "balance_sheet",
                "cashflow",
                "runway",
                "goal",
                "plan",
                "retirement",
                "projection",
                "household",
                "monte",
                "carlo",
            ],
        ),
    }
}

fn concise_example(name: &str) -> Value {
    match name {
        "run_monte_carlo" => json!({
            "portfolio_key": "us_tech_growth",
            "model": "student_t_factor",
            "horizon_weeks": 52,
            "num_paths": 10000,
            "rebalance_frequency": "periodic",
            "rebalance_every_weeks": 13,
            "target_returns": [-0.20, 0.0, 0.15],
            "compare_portfolio_holdings": { "NVDA": 0.25, "MSFT": 0.25, "GLD": 0.25, "SHY": 0.25 },
            "compare_label": "Hedged sleeve"
        }),
        "list_portfolios" => json!({ "include_samples": true }),
        "get_mtm_valuation" => json!({ "portfolio_id": "<id>", "reporting_currency": "JPY" }),
        "optimize_portfolio" => json!({
            "portfolio_id": "<id>",
            "goal": "stress_hardened",
            "candidate_tickers": ["CASH", "SHY", "GLD"],
            "max_turnover": 0.20
        }),
        "run_stress_pack" => json!({ "portfolio_id": "<id>" }),
        "ask_analysis" => json!({
            "prompt": "Stress my portfolio for an AI capex unwind and show the waterfall",
            "portfolio_id": "<id>"
        }),
        _ => json!({}),
    }
}

fn trim_summary(desc: &str) -> String {
    let first_sentence = desc
        .split(". ")
        .next()
        .unwrap_or(desc)
        .trim()
        .trim_end_matches('.');
    if first_sentence.chars().count() <= 165 {
        format!("{first_sentence}.")
    } else {
        let mut s: String = first_sentence.chars().take(162).collect();
        s.push_str("...");
        s
    }
}

fn workflow_recipes() -> Vec<WorkflowRecipe> {
    vec![
        WorkflowRecipe {
            id: "workflow:portfolio_monte_carlo_checkup",
            title: "1-Year Fat-Tail Monte Carlo Checkup ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Resolves your default saved portfolio server-side (return:false) and runs a 10,000-path Student-t Monte Carlo returning compact quantiles, VaR/ES, drawdowns, and top tail drivers.",
            tags: &["monte", "carlo", "mc", "var", "es", "drawdown", "checkup", "simulation"],
            pipeline: json!({
                "steps": [
                    { "id": "books", "tool": "list_portfolios", "arguments": { "include_samples": false }, "return": false },
                    {
                        "id": "mc",
                        "tool": "run_monte_carlo",
                        "arguments": {
                            "portfolio_id": "$books.saved_portfolios[0].id",
                            "model": "student_t_factor",
                            "horizon_weeks": 52,
                            "num_paths": 10000,
                            "target_returns": [-0.20, 0.0, 0.15]
                        },
                        "select": ["portfolio_name", "model", "horizon_weeks", "distribution", "drawdowns", "goal_probabilities", "tail_drivers"]
                    }
                ],
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:optimize_and_verify_monte_carlo",
            title: "Optimize + CRN Before-vs-After Monte Carlo Proof ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Optimizes a portfolio for stress resilience, then evaluates BEFORE vs AFTER weights on identical Monte Carlo paths (Common Random Numbers) to quantify exact ΔES99 and outperformance odds.",
            tags: &["optimize", "hedge", "rebalance", "monte", "carlo", "compare", "crn", "before", "after"],
            pipeline: json!({
                "steps": [
                    {
                        "id": "opt",
                        "tool": "optimize_portfolio",
                        "arguments": {
                            "portfolio_key": "us_tech_growth",
                            "goal": "stress_hardened",
                            "candidate_tickers": ["CASH", "SHY", "GLD"],
                            "max_turnover": 0.25,
                            "include_frontier": false
                        },
                        "select": ["goal", "feasible", "optimized.holdings", "current.annualized_vol", "optimized.annualized_vol"]
                    },
                    {
                        "id": "mc",
                        "tool": "run_monte_carlo",
                        "arguments": {
                            "portfolio_key": "us_tech_growth",
                            "compare_portfolio_holdings": "$opt.optimized.holdings",
                            "compare_label": "Stress-hardened target",
                            "model": "student_t_factor",
                            "horizon_weeks": 52,
                            "num_paths": 10000
                        },
                        "select": ["distribution.p50_return", "distribution.es_99_pct", "drawdowns.max_drawdown_p95", "comparison"]
                    }
                ],
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:daily_risk_and_stress_brief",
            title: "Daily Portfolio Risk + 9-Scenario Stress Pack Brief ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Chains list_portfolios -> MTM valuation + structural risk analytics + 9-scenario Stress Pack with strict field selection for minimal token usage.",
            tags: &["daily", "review", "risk", "stress", "mtm", "valuation", "brief"],
            pipeline: json!({
                "steps": [
                    { "id": "books", "tool": "list_portfolios", "arguments": { "include_samples": false }, "return": false },
                    { "id": "mtm", "tool": "get_mtm_valuation", "arguments": { "portfolio_id": "$books.saved_portfolios[0].id" }, "select": ["summary", "reporting_currency", "as_of_date"] },
                    { "id": "pack", "tool": "run_stress_pack", "arguments": { "portfolio_id": "$books.saved_portfolios[0].id" }, "select": ["portfolio_name", "scenarios[0..4]"] }
                ],
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:regime_stress_and_reverse_stress",
            title: "2-State Markov Regime-Switching MC + Reverse Stress ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Simulates calm-to-stress correlation/vol jumps alongside minimum-Mahalanobis reverse stress to find the most plausible crisis causing a -20% drawdown.",
            tags: &["regime", "markov", "crash", "reverse", "stress", "tail", "monte", "carlo"],
            pipeline: json!({
                "steps": [
                    {
                        "id": "mc",
                        "tool": "run_monte_carlo",
                        "arguments": { "portfolio_key": "us_tech_growth", "model": "regime_switching", "horizon_weeks": 52, "num_paths": 10000 },
                        "select": ["stress_regime_occupancy", "distribution", "drawdowns"]
                    },
                    {
                        "id": "rev",
                        "tool": "run_reverse_stress_test",
                        "arguments": { "portfolio_key": "us_tech_growth", "target_loss_pct": 0.20 },
                        "select": ["achieved_loss_pct", "mahalanobis_distance", "plausibility_tier", "top_factor_shocks"]
                    }
                ],
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:interactive_chart_analysis",
            title: "Interactive Analysis with Inline Chart Widget ($0)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: true,
            summary: "Executes ask_analysis via nami_execute, forwarding the interactive nami-chart-v1 MCP Apps chart spec via _meta with zero extra chart tokens.",
            tags: &["chart", "interactive", "waterfall", "heatmap", "compare", "explain", "ask"],
            pipeline: json!({
                "tool": "ask_analysis",
                "arguments": { "prompt": "Compare AI Capex Unwind before and after trimming top holding by 10%" },
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:predictive_var_check",
            title: "1-Week FHS Predictive VaR/ES Baseline ($0)",
            cost: "$0",
            requires_predictive: true,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Checks predictive stress budget/saved sets and runs the zero-AI 1-week FHS baseline in a single round-trip.",
            tags: &["predictive", "fhs", "var", "es", "1w", "tail"],
            pipeline: json!({
                "steps": [
                    { "id": "status", "tool": "predictive_stress_read", "arguments": { "action": "status" } },
                    { "id": "base", "tool": "run_predictive_stress_baseline", "arguments": { "selector": { "portfolio_key": "us_tech_growth" }, "tier": "preview", "seed": 42 }, "select": ["run_id", "books[0].baseline.metrics"] }
                ],
                "output": { "mode": "compact" }
            }),
        },
        WorkflowRecipe {
            id: "workflow:household_wealth_checkup",
            title: "Household Net Worth, Liquidity Runway & Goal Health ($0)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: true,
            requires_interactive: false,
            summary: "Fetches net worth, liquidity runway, and wealth insights in a single compact round-trip.",
            tags: &["wealth", "net_worth", "runway", "cashflow", "goals", "household"],
            pipeline: json!({
                "steps": [
                    { "id": "nw", "tool": "get_net_worth", "arguments": {} },
                    { "id": "rw", "tool": "get_liquidity_runway", "arguments": {} },
                    { "id": "ins", "tool": "get_wealth_insights", "arguments": {} }
                ],
                "output": { "mode": "compact" }
            }),
        },
    ]
}

fn expand_query_tokens(query: &str) -> Vec<String> {
    let raw: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut expanded = Vec::with_capacity(raw.len() * 2);
    let mut seen = HashSet::new();
    let mut push = |tok: String| {
        if seen.insert(tok.clone()) {
            expanded.push(tok);
        }
    };
    for tok in raw {
        let syns: &[&str] = match tok.as_str() {
            "mc" | "montecarlo" | "monte-carlo" => &["monte", "carlo", "simulation", "var", "es"],
            "sim" | "simulate" | "simulation" => &["monte", "carlo", "whatif", "paths"],
            "cvar" | "tail" | "tailrisk" => &["es", "var", "monte", "carlo", "drawdown"],
            "ruin" | "depletion" | "swr" | "withdrawal" | "retirement" => {
                &["monte", "carlo", "depletion", "cashflow", "wealth"]
            }
            "hedge" | "rebalance" | "allocation" => &["optimize", "frontier", "whatif"],
            "nav" | "mark" | "mtm" | "fx" => &["valuation", "mtm", "currency"],
            "chart" | "plot" | "graph" | "visual" | "visualize" => {
                &["visualize", "analysis", "waterfall", "heatmap"]
            }
            "crisis" | "crash" | "shock" | "tariff" | "inflation" => {
                &["stress", "replay", "scenario", "shocks"]
            }
            "beta" | "factor" | "exposures" => &["profile", "risk", "factors"],
            _ => &[],
        };
        push(tok);
        for &s in syns {
            push(s.to_string());
        }
    }
    expanded
}

fn build_catalog_entries(underlying_defs: &[Value]) -> Vec<CatalogEntry> {
    let empty_args = Map::new();
    let mut out = Vec::with_capacity(underlying_defs.len());
    for def in underlying_defs {
        let Some(name) = def.get("name").and_then(Value::as_str) else {
            continue;
        };
        if is_gateway_tool(name) {
            continue;
        }
        let desc = def.get("description").and_then(Value::as_str).unwrap_or("");
        let schema = def.get("inputSchema").cloned().unwrap_or_else(|| json!({}));
        let annotations = def.get("annotations").cloned().unwrap_or_else(|| json!({}));
        let read_only = annotations
            .get("readOnlyHint")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let required_params: Vec<String> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut key_params: Vec<String> = schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|props| {
                props
                    .keys()
                    .filter(|k| !required_params.contains(k))
                    .take(8)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        key_params.sort();

        let (category, cost, tags) = classify_tool_meta(name);
        let scope = if let Some(s) = crate::mcp_analysis::required_scope(name) {
            s
        } else {
            crate::mcp_wealth::required_scope_for_tool(name, &empty_args)
        };

        out.push(CatalogEntry {
            name: name.to_string(),
            category,
            cost,
            scope,
            read_only,
            summary: trim_summary(desc),
            required_params,
            key_params,
            tags,
            schema,
            annotations,
            example: concise_example(name),
        });
    }
    out
}

fn score_entry(entry: &CatalogEntry, tokens: &[String]) -> f64 {
    if tokens.is_empty() {
        return 1.0;
    }
    let name_l = entry.name.to_ascii_lowercase();
    let summary_l = entry.summary.to_ascii_lowercase();
    let params_l = format!(
        "{} {}",
        entry.required_params.join(" "),
        entry.key_params.join(" ")
    )
    .to_ascii_lowercase();

    let mut score = 0.0_f64;
    for tok in tokens {
        if name_l == *tok {
            score += 12.0;
        } else if name_l.contains(tok) {
            score += 6.0;
        }
        if entry.category == tok {
            score += 4.5;
        }
        if entry.tags.iter().any(|t| *t == tok) {
            score += 3.5;
        } else if entry.tags.iter().any(|t| t.contains(tok.as_str())) {
            score += 1.8;
        }
        if summary_l.contains(tok) {
            score += 2.0;
        }
        if params_l.contains(tok) {
            score += 1.5;
        }
    }
    score
}

/// Handle `nami_search` — compact zero-cost capability, schema, workflow, and resource discovery.
pub fn handle_gateway_search(
    state: &AppState,
    caller: &McpCaller,
    origin: &str,
    args: &Map<String, Value>,
    underlying_defs: &[Value],
    static_resources: &[Value],
) -> Value {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let category = args
        .get("category")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    let zero_cost_only = args
        .get("zero_cost_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let exact_names: Vec<String> = args
        .get("names")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let detail = args
        .get("detail")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "compact" | "schema" | "full"))
        .unwrap_or_else(|| {
            if !exact_names.is_empty() {
                "schema".to_string()
            } else {
                "compact".to_string()
            }
        });
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 25))
        .unwrap_or(if !exact_names.is_empty() {
            exact_names.len().clamp(1, 25)
        } else {
            8
        });

    let entries = build_catalog_entries(underlying_defs);
    let total_catalog_ops = entries.len();
    let is_browse_all = query.is_empty() || query.eq_ignore_ascii_case("all") || query == "*";
    let tokens = if is_browse_all {
        Vec::new()
    } else {
        expand_query_tokens(query)
    };

    // Category breakdown counts for quick orientation (~40 tokens)
    let mut cat_counts: HashMap<&'static str, usize> = HashMap::new();
    for e in &entries {
        *cat_counts.entry(e.category).or_insert(0) += 1;
    }

    // 1. Operations matching
    let mut matched_ops: Vec<(f64, &CatalogEntry)> = Vec::new();
    if category != "workflows" && category != "resources" {
        for e in &entries {
            if !exact_names.is_empty() {
                if exact_names.iter().any(|n| n.eq_ignore_ascii_case(&e.name)) {
                    matched_ops.push((100.0, e));
                }
                continue;
            }
            if category != "all" && e.category != category {
                continue;
            }
            if zero_cost_only && e.cost == "paid_ai" {
                continue;
            }
            let sc = score_entry(e, &tokens);
            if is_browse_all || sc > 0.0 {
                matched_ops.push((sc, e));
            }
        }
        matched_ops.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        matched_ops.truncate(limit);
    }

    // 2. Workflows matching (included when category is "all" or "workflows", or query mentions workflow/pipeline/recipe)
    let mut matched_workflows: Vec<Value> = Vec::new();
    if exact_names.is_empty()
        && (category == "workflows"
            || (category == "all"
                && (is_browse_all
                    || tokens.iter().any(|t| {
                        matches!(
                            t.as_str(),
                            "workflow"
                                | "pipeline"
                                | "recipe"
                                | "monte"
                                | "carlo"
                                | "optimize"
                                | "daily"
                        )
                    }))))
    {
        for wf in workflow_recipes() {
            if wf.requires_predictive && !state.config.predictive_stress_enabled {
                continue;
            }
            if wf.requires_personal_wealth && !state.config.personal_wealth_enabled {
                continue;
            }
            if wf.requires_interactive && !state.config.interactive_analysis_enabled {
                continue;
            }
            let hit = is_browse_all
                || category == "workflows"
                || tokens.iter().any(|t| {
                    wf.id.contains(t.as_str())
                        || wf.title.to_ascii_lowercase().contains(t.as_str())
                        || wf.tags.iter().any(|tag| tag.contains(t.as_str()))
                });
            if hit {
                let mut obj = json!({
                    "id": wf.id,
                    "title": wf.title,
                    "cost": wf.cost,
                    "summary": wf.summary,
                });
                if detail != "compact" || category == "workflows" {
                    obj["nami_execute_example"] = wf.pipeline;
                }
                matched_workflows.push(obj);
            }
        }
        matched_workflows.truncate(if category == "workflows" { 10 } else { 3 });
    }

    // 3. Resources matching (when category == "resources" or query explicitly mentions resource/nami://)
    let mut matched_resources: Vec<Value> = Vec::new();
    if exact_names.is_empty()
        && (category == "resources"
            || tokens
                .iter()
                .any(|t| matches!(t.as_str(), "resource" | "resources" | "uri" | "methodology")))
    {
        for r in static_resources {
            let uri = r.get("uri").and_then(Value::as_str).unwrap_or("");
            let name = r.get("name").and_then(Value::as_str).unwrap_or("");
            let desc = r.get("description").and_then(Value::as_str).unwrap_or("");
            let hay = format!("{uri} {name} {desc}").to_ascii_lowercase();
            if is_browse_all
                || category == "resources"
                || tokens.iter().any(|t| hay.contains(t.as_str()))
            {
                matched_resources.push(json!({
                    "uri": uri,
                    "name": name,
                    "summary": trim_summary(desc),
                }));
            }
        }
    }

    // Format matched operation cards according to `detail`
    let ops_json: Vec<Value> = matched_ops
        .iter()
        .map(|(_, e)| {
            let allowed = caller.has_scope(e.scope);
            let mut card = json!({
                "name": e.name,
                "category": e.category,
                "cost": e.cost,
                "read_only": e.read_only,
                "scope": e.scope,
                "authorized": allowed,
                "summary": e.summary,
                "required_params": e.required_params,
                "key_params": e.key_params,
            });
            if detail == "schema" || detail == "full" {
                card["inputSchema"] = e.schema.clone();
            }
            if detail == "full" {
                card["annotations"] = e.annotations.clone();
                if !e.example.as_object().is_none_or(Map::is_empty) {
                    card["example_arguments"] = e.example.clone();
                }
            }
            card
        })
        .collect();

    // Concise Markdown summary (strictly token-lean!)
    let mut md = String::new();
    let _ = writeln!(
        md,
        "**nami_search** ({} matches / {total_catalog_ops} enabled ops · detail={detail})",
        ops_json.len()
    );
    if !ops_json.is_empty() {
        for op in &ops_json {
            let name = op["name"].as_str().unwrap_or("");
            let cat = op["category"].as_str().unwrap_or("");
            let cost = op["cost"].as_str().unwrap_or("$0");
            let sum = op["summary"].as_str().unwrap_or("");
            let auth_tag = if op["authorized"].as_bool().unwrap_or(true) {
                ""
            } else {
                " [missing scope]"
            };
            let _ = writeln!(md, "- `{name}` [{cat}, {cost}]{auth_tag}: {sum}");
        }
    }
    if !matched_workflows.is_empty() {
        let _ = writeln!(md, "\n**Workflows ({}):**", matched_workflows.len());
        for wf in &matched_workflows {
            let _ = writeln!(
                md,
                "- `{}` ({}): {}",
                wf["id"].as_str().unwrap_or(""),
                wf["cost"].as_str().unwrap_or("$0"),
                wf["summary"].as_str().unwrap_or("")
            );
        }
    }
    if !matched_resources.is_empty() {
        let _ = writeln!(md, "\n**Resources ({}):**", matched_resources.len());
        for r in &matched_resources {
            let _ = writeln!(
                md,
                "- `{}`: {}",
                r["uri"].as_str().unwrap_or(""),
                r["summary"].as_str().unwrap_or("")
            );
        }
    }
    if ops_json.is_empty() && matched_workflows.is_empty() && matched_resources.is_empty() {
        let _ = writeln!(
            md,
            "No matching operations. Try category='all' or query='monte carlo' / 'optimize' / 'stress' / 'valuation'."
        );
    }

    let mut structured = json!({
        "query": query,
        "category": category,
        "detail": detail,
        "total_enabled_operations": total_catalog_ops,
        "categories": cat_counts,
        "operations": ops_json,
        "hint": if detail == "compact" {
            "Call nami_search(names=[...], detail='schema') for exact parameter schemas, or invoke directly via nami_execute(tool=..., arguments=...) or nami_execute(steps=[...])."
        } else {
            "Execute via nami_execute(tool=..., arguments=...) or chain multiple steps in nami_execute(steps=[...])."
        },
        "origin": origin,
    });
    if !matched_workflows.is_empty() {
        structured["workflows"] = Value::Array(matched_workflows);
    }
    if !matched_resources.is_empty() {
        structured["resources"] = Value::Array(matched_resources);
    }

    tool_ok(md, structured)
}

// ---------------------------------------------------------------------------
// `$step_id.path[0].field` Interpolation Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum PathSegment {
    Key(String),
    Index(isize),
    Slice(usize, usize),
}

fn parse_path(path: &str) -> Result<Vec<PathSegment>, String> {
    let mut segs = Vec::new();
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '.' {
            i += 1;
            continue;
        }
        if chars[i] == '[' {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end] != ']' {
                end += 1;
            }
            if end >= chars.len() {
                return Err(format!("Unclosed '[' in path '{path}'."));
            }
            let inside: String = chars[start..end].iter().collect();
            let trimmed = inside.trim();
            if let Some((a, b)) = trimmed.split_once("..") {
                let lo = a
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid slice start '{a}' in '{path}'."))?;
                let hi = b
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid slice end '{b}' in '{path}'."))?;
                segs.push(PathSegment::Slice(lo, hi));
            } else {
                let idx = trimmed
                    .parse::<isize>()
                    .map_err(|_| format!("Invalid array index '{trimmed}' in '{path}'."))?;
                segs.push(PathSegment::Index(idx));
            }
            i = end + 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
            i += 1;
        }
        let key: String = chars[start..i].iter().collect();
        if !key.is_empty() {
            segs.push(PathSegment::Key(key));
        }
    }
    if segs.len() > MAX_REF_DEPTH {
        return Err(format!(
            "Path '{path}' exceeds max depth of {MAX_REF_DEPTH}."
        ));
    }
    Ok(segs)
}

fn lookup_path(root: &Value, segs: &[PathSegment]) -> Option<Value> {
    let mut cur = root.clone();
    for seg in segs {
        match seg {
            PathSegment::Key(k) => {
                if k == "length" {
                    if let Some(arr) = cur.as_array() {
                        cur = json!(arr.len());
                        continue;
                    }
                    if let Some(obj) = cur.as_object() {
                        cur = json!(obj.len());
                        continue;
                    }
                }
                cur = cur.get(k)?.clone();
            }
            PathSegment::Index(idx) => {
                let arr = cur.as_array()?;
                let resolved = if *idx < 0 {
                    let abs = idx.unsigned_abs();
                    arr.len().checked_sub(abs)?
                } else {
                    *idx as usize
                };
                cur = arr.get(resolved)?.clone();
            }
            PathSegment::Slice(lo, hi) => {
                let arr = cur.as_array()?;
                let start = (*lo).min(arr.len());
                let end = (*hi).min(arr.len());
                if start <= end {
                    cur = Value::Array(arr[start..end].to_vec());
                } else {
                    cur = Value::Array(Vec::new());
                }
            }
        }
    }
    Some(cur)
}

fn resolve_single_ref(expr: &str, outputs: &HashMap<String, Value>) -> Result<Value, String> {
    let cleaned = expr.trim();
    if cleaned.is_empty() {
        return Err("Empty $step reference.".to_string());
    }
    // Split leading step_id before first '.' or '['
    let split_pos = cleaned.find(['.', '[']).unwrap_or(cleaned.len());
    let step_id = &cleaned[..split_pos];
    let rest = &cleaned[split_pos..];
    let root = outputs.get(step_id).ok_or_else(|| {
        format!(
            "Reference '${cleaned}' targets unknown or future step '{step_id}'. Ensure step '{step_id}' precedes this step."
        )
    })?;
    if rest.is_empty() {
        return Ok(root.clone());
    }
    let segs = parse_path(rest)?;
    lookup_path(root, &segs).ok_or_else(|| {
        format!(
            "Reference '${cleaned}' did not resolve to any value in output of step '{step_id}'."
        )
    })
}

fn value_to_inline_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Recursively resolve `"$step.path"` (exact typed replacement) and `"prefix ${step.path} suffix"`
/// (string interpolation) inside step arguments.
pub(crate) fn resolve_step_references(
    val: &Value,
    outputs: &HashMap<String, Value>,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_REF_DEPTH {
        return Err("Arguments nesting exceeds maximum reference resolution depth.".to_string());
    }
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            // Exact typed reference: "$step_id.foo[0].bar" or "${step_id.foo[0].bar}"
            if let Some(inner) = trimmed.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
                if !inner.contains("${") && !inner.contains('}') {
                    return resolve_single_ref(inner, outputs);
                }
            }
            if let Some(after) = trimmed.strip_prefix('$') {
                let is_step_ref = after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && !after.contains(char::is_whitespace);
                if is_step_ref {
                    return resolve_single_ref(after, outputs);
                }
            }
            // Embedded template interpolation: "saved:${books.saved_portfolios[0].id}"
            if s.contains("${") {
                let mut out = String::with_capacity(s.len());
                let mut rest = s.as_str();
                while let Some(open) = rest.find("${") {
                    out.push_str(&rest[..open]);
                    let after_open = &rest[open + 2..];
                    let Some(close) = after_open.find('}') else {
                        return Err(format!("Unclosed '${{' template in '{s}'."));
                    };
                    let expr = &after_open[..close];
                    let resolved = resolve_single_ref(expr, outputs)?;
                    out.push_str(&value_to_inline_str(&resolved));
                    rest = &after_open[close + 1..];
                }
                out.push_str(rest);
                return Ok(Value::String(out));
            }
            Ok(Value::String(s.clone()))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(resolve_step_references(item, outputs, depth + 1)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_step_references(v, outputs, depth + 1)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

/// Validate `$ref` syntax & ordering during `dry_run: true` without requiring runtime outputs.
fn validate_ref_syntax(
    val: &Value,
    prior_ids: &HashSet<String>,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_REF_DEPTH {
        return Err("Arguments nesting exceeds maximum depth.".to_string());
    }
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(inner) = trimmed.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
                if !inner.contains("${") && !inner.contains('}') {
                    return check_ref_target(inner, prior_ids);
                }
            }
            if let Some(after) = trimmed.strip_prefix('$') {
                if after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && !after.contains(char::is_whitespace)
                {
                    return check_ref_target(after, prior_ids);
                }
            }
            if s.contains("${") {
                let mut rest = s.as_str();
                while let Some(open) = rest.find("${") {
                    let after_open = &rest[open + 2..];
                    let Some(close) = after_open.find('}') else {
                        return Err(format!("Unclosed '${{' template in '{s}'."));
                    };
                    check_ref_target(&after_open[..close], prior_ids)?;
                    rest = &after_open[close + 1..];
                }
            }
            Ok(())
        }
        Value::Array(arr) => {
            for item in arr {
                validate_ref_syntax(item, prior_ids, depth + 1)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for v in map.values() {
                validate_ref_syntax(v, prior_ids, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_ref_target(expr: &str, prior_ids: &HashSet<String>) -> Result<(), String> {
    let cleaned = expr.trim();
    let split_pos = cleaned.find(['.', '[']).unwrap_or(cleaned.len());
    let step_id = &cleaned[..split_pos];
    if !prior_ids.contains(step_id) {
        return Err(format!(
            "Reference '${cleaned}' refers to unknown or future step '{step_id}'."
        ));
    }
    let rest = &cleaned[split_pos..];
    if !rest.is_empty() {
        let _ = parse_path(rest)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output Projection & Token-Compaction Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct OutputProjection {
    pub mode: String, // "summary" | "compact" | "full"
    pub select: Vec<String>,
    pub omit: Vec<String>,
    pub max_items: usize,
    pub max_bytes: Option<usize>,
    pub include_text: bool,
}

impl Default for OutputProjection {
    fn default() -> Self {
        Self {
            mode: "compact".to_string(),
            select: Vec::new(),
            omit: Vec::new(),
            max_items: DEFAULT_COMPACT_MAX_ITEMS,
            max_bytes: None,
            include_text: true,
        }
    }
}

fn parse_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_output_projection(obj: Option<&Map<String, Value>>) -> OutputProjection {
    let Some(m) = obj else {
        return OutputProjection::default();
    };
    let mode = m
        .get("mode")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "summary" | "compact" | "full"))
        .unwrap_or_else(|| "compact".to_string());
    let max_items = m
        .get("max_items")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 200))
        .unwrap_or(if mode == "full" {
            200
        } else {
            DEFAULT_COMPACT_MAX_ITEMS
        });
    let max_bytes = m
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(512, 200_000));
    let include_text = m
        .get("include_text")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    OutputProjection {
        mode,
        select: parse_string_array(m.get("select")),
        omit: parse_string_array(m.get("omit")),
        max_items,
        max_bytes,
        include_text,
    }
}

fn remove_path(val: &mut Value, segs: &[PathSegment]) {
    if segs.is_empty() {
        return;
    }
    if segs.len() == 1 {
        if let PathSegment::Key(ref k) = segs[0] {
            if let Some(obj) = val.as_object_mut() {
                obj.remove(k);
            }
        }
        return;
    }
    if let PathSegment::Key(ref k) = segs[0] {
        if let Some(child) = val.get_mut(k) {
            remove_path(child, &segs[1..]);
        }
    }
}

fn compact_value(val: &Value, max_items: usize, summary_only: bool) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                if summary_only {
                    // In summary mode, drop bulky arrays/histograms/matrices to keep payload ultra-small
                    if matches!(
                        k.as_str(),
                        "histogram"
                            | "fan_chart"
                            | "correlation_matrix"
                            | "per_name"
                            | "frontier"
                            | "raw_positions"
                            | "analog_event_returns"
                    ) {
                        continue;
                    }
                    if matches!(v, Value::Array(arr) if arr.len() > 5) {
                        out.insert(
                            format!("{k}_count"),
                            json!(v.as_array().map_or(0, Vec::len)),
                        );
                        continue;
                    }
                }
                let compacted = compact_value(v, max_items, summary_only);
                // Omit empty arrays/objects only in compact/summary mode if not a primary field
                if matches!(&compacted, Value::Array(a) if a.is_empty())
                    && matches!(
                        k.as_str(),
                        "warnings" | "histogram" | "fan_chart" | "goal_probabilities"
                    )
                {
                    continue;
                }
                out.insert(k.clone(), compacted);
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            let cap = if summary_only {
                max_items.min(5)
            } else {
                max_items
            };
            if arr.len() <= cap {
                Value::Array(
                    arr.iter()
                        .map(|x| compact_value(x, max_items, summary_only))
                        .collect(),
                )
            } else {
                let mut items: Vec<Value> = arr[..cap]
                    .iter()
                    .map(|x| compact_value(x, max_items, summary_only))
                    .collect();
                items.push(json!({
                    "_truncated": true,
                    "shown": cap,
                    "total": arr.len(),
                }));
                Value::Array(items)
            }
        }
        other => other.clone(),
    }
}

pub(crate) fn apply_projection(raw: &Value, proj: &OutputProjection) -> Value {
    // 1. Apply `select` allowlist when provided
    let mut working = if !proj.select.is_empty() {
        let mut selected = Map::new();
        for expr in &proj.select {
            if let Ok(segs) = parse_path(expr) {
                if let Some(found) = lookup_path(raw, &segs) {
                    selected.insert(expr.clone(), found);
                }
            }
        }
        Value::Object(selected)
    } else {
        raw.clone()
    };

    // 2. Apply `omit` blocklist
    for expr in &proj.omit {
        if let Ok(segs) = parse_path(expr) {
            remove_path(&mut working, &segs);
        }
    }

    // 3. Compact or summarize according to mode
    let mut projected = match proj.mode.as_str() {
        "full" => working,
        "summary" => compact_value(&working, proj.max_items, true),
        _ => compact_value(&working, proj.max_items, false),
    };

    // 4. Enforce optional `max_bytes` soft budget by tightening array caps if needed
    if let Some(budget) = proj.max_bytes {
        let len = serde_json::to_string(&projected).map_or(0, |s| s.len());
        if len > budget {
            let tighter = compact_value(&projected, 5, true);
            let tight_len = serde_json::to_string(&tighter).map_or(0, |s| s.len());
            if tight_len <= budget {
                projected = tighter;
            } else {
                let mut trimmed = Map::new();
                trimmed.insert("_budget_trimmed".to_string(), json!(true));
                trimmed.insert("original_bytes".to_string(), json!(len));
                trimmed.insert("max_bytes".to_string(), json!(budget));
                if let Some(obj) = tighter.as_object() {
                    let mut used = 128usize;
                    for (k, v) in obj {
                        let piece = serde_json::to_string(v).map_or(0, |s| s.len()) + k.len() + 6;
                        if used + piece <= budget {
                            trimmed.insert(k.clone(), v.clone());
                            used += piece;
                        }
                    }
                }
                projected = Value::Object(trimmed);
            }
        }
    }

    projected
}

// ---------------------------------------------------------------------------
// Pipeline Execution Engine (`nami_execute`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PlannedStep {
    id: String,
    tool: String,
    raw_args: Value,
    return_output: bool,
    step_select: Vec<String>,
    step_omit: Vec<String>,
    step_max_items: Option<usize>,
}

fn parse_planned_steps(args: &Map<String, Value>) -> Result<(Vec<PlannedStep>, bool), String> {
    let has_steps = args.get("steps").is_some_and(|v| !v.is_null());
    let has_tool = args
        .get("tool")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    if has_steps && has_tool {
        return Err(
            "Provide either 'tool' (single operation) OR 'steps' (pipeline), not both.".to_string(),
        );
    }
    if !has_steps && !has_tool {
        return Err(
            "Missing 'tool' or 'steps'. Call nami_search first to discover available operations."
                .to_string(),
        );
    }

    if has_tool {
        let tool = args
            .get("tool")
            .and_then(Value::as_str)
            .unwrap()
            .trim()
            .to_string();
        let raw_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if !raw_args.is_object() {
            return Err("'arguments' must be a JSON object.".to_string());
        }
        return Ok((
            vec![PlannedStep {
                id: "result".to_string(),
                tool,
                raw_args,
                return_output: true,
                step_select: Vec::new(),
                step_omit: Vec::new(),
                step_max_items: None,
            }],
            false,
        ));
    }

    let Some(arr) = args.get("steps").and_then(Value::as_array) else {
        return Err("'steps' must be a non-empty array of step objects.".to_string());
    };
    if arr.is_empty() {
        return Err("'steps' must contain at least 1 step.".to_string());
    }
    if arr.len() > MAX_PIPELINE_STEPS {
        return Err(format!(
            "Pipeline has {} steps; maximum allowed is {MAX_PIPELINE_STEPS}.",
            arr.len()
        ));
    }

    let mut steps = Vec::with_capacity(arr.len());
    let mut seen_ids = HashSet::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(format!("steps[{idx}] must be a JSON object."));
        };
        let Some(tool) = obj
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(format!("steps[{idx}] is missing required string 'tool'."));
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("step{}", idx + 1));
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "steps[{idx}].id '{id}' must contain only ASCII letters, digits, '_', or '-'."
            ));
        }
        if !seen_ids.insert(id.clone()) {
            return Err(format!("Duplicate pipeline step id '{id}'."));
        }
        let raw_args = obj.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if !raw_args.is_object() {
            return Err(format!("steps[{idx}].arguments must be a JSON object."));
        }
        let return_output = obj.get("return").and_then(Value::as_bool).unwrap_or(true);
        let step_select = parse_string_array(obj.get("select"));
        let step_omit = parse_string_array(obj.get("omit"));
        let step_max_items = obj
            .get("max_items")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, 200));

        steps.push(PlannedStep {
            id,
            tool: tool.to_string(),
            raw_args,
            return_output,
            step_select,
            step_omit,
            step_max_items,
        });
    }

    Ok((steps, true))
}

/// Check if an incoming `nami_execute` call contains any long-running step (for SSE keepalive).
pub fn execute_args_need_sse(args: &Value, long_running_tools: &[&str]) -> bool {
    if let Some(tool) = args.get("tool").and_then(Value::as_str) {
        return long_running_tools.contains(&tool);
    }
    if let Some(steps) = args.get("steps").and_then(Value::as_array) {
        return steps.iter().any(|s| {
            s.get("tool")
                .and_then(Value::as_str)
                .is_some_and(|t| long_running_tools.contains(&t))
        });
    }
    false
}

/// Execute a single tool or chained pipeline via `nami_execute`, delegating every step through
/// `crate::mcp::dispatch_underlying_tool_call` so flags, scopes, metering, and audits are identical.
pub async fn handle_gateway_execute(
    state: &AppState,
    ctx: &RequestContext,
    caller: &McpCaller,
    origin: &str,
    args: &Map<String, Value>,
    known_tool_names: &HashSet<String>,
) -> Value {
    let (steps, is_pipeline) = match parse_planned_steps(args) {
        Ok(v) => v,
        Err(msg) => return tool_err(msg),
    };
    let global_proj = parse_output_projection(args.get("output").and_then(Value::as_object));
    let dry_run = args
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_paid_steps = args
        .get("allow_paid_steps")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let continue_on_error = args
        .get("on_error")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("continue"));

    // Preflight validation across all steps (forbid recursion, validate existence/flags/$ref order)
    let mut prior_ids = HashSet::new();
    let mut plan_rows = Vec::with_capacity(steps.len());
    for step in &steps {
        if step.tool == GATEWAY_EXECUTE_TOOL {
            return tool_err(
                "Recursive calls to 'nami_execute' inside 'nami_execute' are forbidden.",
            );
        }
        if step.tool != GATEWAY_SEARCH_TOOL && !known_tool_names.contains(&step.tool) {
            return tool_err(format!(
                "Operation '{}' is not enabled or does not exist. Call nami_search to list available operations.",
                step.tool
            ));
        }
        if let Err(ref_err) = validate_ref_syntax(&step.raw_args, &prior_ids, 0) {
            return tool_err(format!("Step '{}' ({}): {ref_err}", step.id, step.tool));
        }
        let empty_obj = Map::new();
        let raw_map = step.raw_args.as_object().unwrap_or(&empty_obj);
        let paid = is_paid_ai_operation(&step.tool, raw_map);
        if is_pipeline && paid && !allow_paid_steps {
            return tool_err(format!(
                "Step '{}' calls paid AI operation '{}' inside a multi-step pipeline. Re-run with allow_paid_steps=true (or switch to deterministic_preset / zero-AI equivalent) to authorize billable AI execution.",
                step.id, step.tool
            ));
        }
        if step.tool != GATEWAY_SEARCH_TOOL {
            if let Err(scope_err) = crate::mcp_wealth::check_tool_scope(caller, &step.tool, raw_map)
            {
                if dry_run {
                    plan_rows.push(json!({
                        "id": step.id,
                        "tool": step.tool,
                        "paid_ai": paid,
                        "authorized": false,
                        "scope_error": scope_err,
                        "return": step.return_output,
                    }));
                    prior_ids.insert(step.id.clone());
                    continue;
                }
                return tool_err(format!("Step '{}' ({}): {scope_err}", step.id, step.tool));
            }
        }
        plan_rows.push(json!({
            "id": step.id,
            "tool": step.tool,
            "paid_ai": paid,
            "authorized": true,
            "return": step.return_output,
        }));
        prior_ids.insert(step.id.clone());
    }

    if dry_run {
        let all_auth = plan_rows
            .iter()
            .all(|r| r["authorized"].as_bool().unwrap_or(false));
        let any_paid = plan_rows
            .iter()
            .any(|r| r["paid_ai"].as_bool().unwrap_or(false));
        let text = format!(
            "Dry run valid ({} step(s), authorized={all_auth}, contains_paid_ai={any_paid}). Zero operations executed.",
            plan_rows.len()
        );
        return tool_ok(
            text,
            json!({
                "dry_run": true,
                "authorized": all_auth,
                "contains_paid_ai": any_paid,
                "steps": plan_rows,
            }),
        );
    }

    // Execute steps sequentially, caching full structuredContent in RAM for downstream `$step.path`
    let mut step_outputs_full: HashMap<String, Value> = HashMap::with_capacity(steps.len());
    let mut returned_steps: Map<String, Value> = Map::new();
    let mut step_summaries: Vec<String> = Vec::new();
    let mut last_meta: Option<Value> = None;
    let mut any_error = false;
    let mut raw_total_bytes = 0usize;

    for step in &steps {
        let resolved_val = match resolve_step_references(&step.raw_args, &step_outputs_full, 0) {
            Ok(v) => v,
            Err(err_msg) => {
                any_error = true;
                if !continue_on_error {
                    return tool_err(format!("Step '{}' ({}): {err_msg}", step.id, step.tool));
                }
                returned_steps.insert(
                    step.id.clone(),
                    json!({ "tool": step.tool, "is_error": true, "error": err_msg }),
                );
                step_summaries.push(format!(
                    "- `{}` ({}): ERROR — {err_msg}",
                    step.id, step.tool
                ));
                continue;
            }
        };
        let resolved_map = resolved_val.as_object().cloned().unwrap_or_default();

        // Re-check paid guard AFTER $ref resolution (e.g. if mode/execution_mode came from a prior step)
        if is_pipeline && is_paid_ai_operation(&step.tool, &resolved_map) && !allow_paid_steps {
            return tool_err(format!(
                "Step '{}' resolved to paid AI operation '{}' inside a multi-step pipeline; set allow_paid_steps=true to proceed.",
                step.id, step.tool
            ));
        }

        let inner_resp = match crate::mcp::dispatch_single_tool(
            state,
            ctx,
            caller,
            origin,
            &step.tool,
            &resolved_map,
        )
        .await
        {
            Ok(resp) => resp,
            Err((_, msg)) => tool_err(msg),
        };

        let is_err = inner_resp
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let inner_text = inner_resp
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if is_err {
            any_error = true;
            if !continue_on_error {
                return tool_err(format!(
                    "Step '{}' ({}) failed: {inner_text}",
                    step.id, step.tool
                ));
            }
            returned_steps.insert(
                step.id.clone(),
                json!({ "tool": step.tool, "is_error": true, "error": inner_text }),
            );
            step_summaries.push(format!(
                "- `{}` ({}): ERROR — {inner_text}",
                step.id, step.tool
            ));
            continue;
        }

        let raw_structured = inner_resp
            .get("structuredContent")
            .cloned()
            .unwrap_or_else(|| json!({ "text": inner_text }));
        raw_total_bytes += serde_json::to_string(&raw_structured).map_or(0, |s| s.len());
        step_outputs_full.insert(step.id.clone(), raw_structured.clone());

        if let Some(meta) = inner_resp.get("_meta").cloned() {
            last_meta = Some(meta);
        }

        if step.return_output {
            let eff_proj = OutputProjection {
                mode: global_proj.mode.clone(),
                select: if !step.step_select.is_empty() {
                    step.step_select.clone()
                } else if !is_pipeline {
                    global_proj.select.clone()
                } else {
                    Vec::new()
                },
                omit: if !step.step_omit.is_empty() {
                    step.step_omit.clone()
                } else if !is_pipeline {
                    global_proj.omit.clone()
                } else {
                    Vec::new()
                },
                max_items: step.step_max_items.unwrap_or(global_proj.max_items),
                max_bytes: global_proj.max_bytes,
                include_text: global_proj.include_text,
            };
            let projected = apply_projection(&raw_structured, &eff_proj);
            if !is_pipeline {
                let text = if global_proj.include_text {
                    if inner_text.len() <= 1_800 {
                        inner_text
                    } else {
                        let mut cut: String = inner_text.chars().take(1_600).collect();
                        cut.push_str("\n...(text truncated; exact values in structuredContent)");
                        cut
                    }
                } else {
                    format!("OK: {} executed ({}).", step.tool, eff_proj.mode)
                };
                let mut payload = tool_ok(text, projected);
                if let (Some(meta), Some(obj)) = (last_meta, payload.as_object_mut()) {
                    obj.insert("_meta".to_string(), meta);
                }
                return payload;
            }
            returned_steps.insert(step.id.clone(), projected);
            let first_line = inner_text.lines().next().unwrap_or("ok");
            step_summaries.push(format!("- `{}` ({}): {first_line}", step.id, step.tool));
        } else {
            step_summaries.push(format!(
                "- `{}` ({}): [kept server-side, 0 output tokens]",
                step.id, step.tool
            ));
        }
    }

    // Pipeline response envelope
    let mut final_structured = json!({
        "pipeline_steps": steps.len(),
        "returned_steps": returned_steps.len(),
        "has_errors": any_error,
        "results": returned_steps,
    });
    if let Some(budget) = global_proj.max_bytes {
        final_structured = apply_projection(
            &final_structured,
            &OutputProjection {
                mode: "full".to_string(),
                max_bytes: Some(budget),
                ..OutputProjection::default()
            },
        );
    }
    let projected_bytes = serde_json::to_string(&final_structured).map_or(0, |s| s.len());
    if let Some(obj) = final_structured.as_object_mut() {
        obj.insert(
            "_token_efficiency".to_string(),
            json!({
                "raw_bytes": raw_total_bytes,
                "returned_bytes": projected_bytes,
                "reduction_pct": if raw_total_bytes > 0 && projected_bytes <= raw_total_bytes {
                    ((1.0 - projected_bytes as f64 / raw_total_bytes as f64) * 1000.0).round() / 10.0
                } else {
                    0.0
                }
            }),
        );
    }

    let text = if global_proj.include_text {
        let mut md = format!(
            "**nami_execute pipeline** ({} steps, {} returned, raw {}B -> {}B)\n",
            steps.len(),
            steps.iter().filter(|s| s.return_output).count(),
            raw_total_bytes,
            projected_bytes
        );
        for line in &step_summaries {
            let _ = writeln!(md, "{line}");
        }
        md
    } else {
        format!("OK: pipeline completed ({} steps).", steps.len())
    };

    let mut payload = tool_ok(text, final_structured);
    if let (Some(meta), Some(obj)) = (last_meta, payload.as_object_mut()) {
        obj.insert("_meta".to_string(), meta);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_exact_typed_and_embedded_template_references() {
        let mut outputs = HashMap::new();
        outputs.insert(
            "books".to_string(),
            json!({
                "saved_portfolios": [
                    { "id": "pf_alpha", "nav": 250000.0, "holdings": { "NVDA": 0.6, "MSFT": 0.4 } }
                ]
            }),
        );
        let args = json!({
            "portfolio_id": "$books.saved_portfolios[0].id",
            "portfolio_key": "saved:${books.saved_portfolios[0].id}",
            "portfolio_nav": "$books.saved_portfolios[0].nav",
            "compare_portfolio_holdings": "$books.saved_portfolios[-1].holdings",
            "count": "$books.saved_portfolios.length"
        });
        let resolved = resolve_step_references(&args, &outputs, 0).unwrap();
        assert_eq!(resolved["portfolio_id"], "pf_alpha");
        assert_eq!(resolved["portfolio_key"], "saved:pf_alpha");
        assert_eq!(resolved["portfolio_nav"], 250000.0);
        assert_eq!(resolved["compare_portfolio_holdings"]["NVDA"], 0.6);
        assert_eq!(resolved["count"], 1);
    }

    #[test]
    fn projection_select_omit_and_truncation_cut_payload_dramatically() {
        let raw = json!({
            "portfolio_name": "Tech",
            "distribution": { "p50_return": 0.12, "es_99_pct": 0.34 },
            "histogram": (0..24).map(|i| json!({"bin": i, "count": 400})).collect::<Vec<_>>(),
            "rows": (0..50).map(|i| json!({"idx": i, "val": i * 2})).collect::<Vec<_>>()
        });
        let selected = apply_projection(
            &raw,
            &OutputProjection {
                mode: "compact".to_string(),
                select: vec![
                    "portfolio_name".to_string(),
                    "distribution.es_99_pct".to_string(),
                    "rows[0..3]".to_string(),
                ],
                ..OutputProjection::default()
            },
        );
        assert_eq!(selected["portfolio_name"], "Tech");
        assert_eq!(selected["distribution.es_99_pct"], 0.34);
        assert_eq!(selected["rows[0..3]"].as_array().unwrap().len(), 3);
        assert!(selected.get("histogram").is_none());

        let summary = apply_projection(
            &raw,
            &OutputProjection {
                mode: "summary".to_string(),
                max_items: 5,
                ..OutputProjection::default()
            },
        );
        let raw_len = serde_json::to_string(&raw).unwrap().len();
        let sum_len = serde_json::to_string(&summary).unwrap().len();
        assert!(
            sum_len < raw_len / 3,
            "summary ({sum_len}B) should be < 1/3 of raw ({raw_len}B)"
        );
    }
}
