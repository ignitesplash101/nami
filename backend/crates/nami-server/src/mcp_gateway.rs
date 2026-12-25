//! Two-tool gateway over the enabled catalog. Only static definitions and search
//! metadata are shared. Dispatch, authorization and accounting remain per step.

use std::borrow::Cow;
use std::sync::OnceLock;

use nami_core::config::McpToolMode;
use std::collections::{HashMap, HashSet};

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

/// Keep common argument paths visible without sending the operation schemas.
pub fn gateway_tool_definitions(interactive_analysis_enabled: bool) -> Vec<Value> {
    let paths = json!({"type":"array","items":{"type":"string"}});
    let cap = json!({"type":"integer","minimum":1,"maximum":200});
    let mut execute = json!({
        "name": GATEWAY_EXECUTE_TOOL,
        "description": "Run tool + arguments (including workflow cards with execute) or 1–8 steps. Bind $id.path[0], hide intermediates with return:false. Select paths to minimize output. Can write or delete data.",
        "inputSchema": {
            "type":"object",
            "properties": {
                "tool":{"type":"string"},
                "arguments":{"type":"object"},
                "steps":{"type":"array","minItems":1,"maxItems":MAX_PIPELINE_STEPS,"items":{
                    "type":"object","required":["tool"],
                    "properties":{
                        "id":{"type":"string"},
                        "tool":{"type":"string"},
                        "arguments":{"type":"object"},
                        "return":{"type":"boolean","default":true},
                        "select":paths,"omit":paths,"max_items":cap
                    }
                }},
                "output":{"type":"object","properties":{
                    "mode":{"type":"string","enum":["compact","summary","full"]},
                    "select":paths,"omit":paths,"max_items":cap,
                    "max_bytes":{"type":"integer","minimum":512,"maximum":200000},
                    "include_text":{"type":"boolean","description":"Add a readable summary after the JSON."}
                }},
                "dry_run":{"type":"boolean","description":"Check plan, scopes and AI use only."},
                "allow_paid_steps":{"type":"boolean","description":"Required for paid AI in steps."},
                "on_error":{"type":"string","enum":["stop","continue"]}
            }
        },
        "annotations": tool_annotations("Execute", false, true, false, true)
    });
    if interactive_analysis_enabled {
        execute["_meta"] = crate::mcp_analysis::mcp_app_tool_meta(
            "Running Nami analytics...",
            "Nami analytics ready",
        );
    }
    vec![
        json!({
            "name":GATEWAY_SEARCH_TOOL,
            "description":"Find portfolio operations by intent. Use names for exact schemas or category for workflows and resources. No AI cost.",
            "inputSchema":{
                "type":"object",
                "properties":{
                    "query":{"type":"string","maxLength":512},
                    "category":{"type":"string","enum":["all","portfolios","valuation","risk","monte_carlo","stress","optimize","analysis","wealth","search","workflows","resources"]},
                    "names":paths,
                    "detail":{"type":"string","enum":["compact","schema","full"]},
                    "zero_cost_only":{"type":"boolean"},
                    "limit":{"type":"integer","minimum":1,"maximum":25},
                    "offset":{"type":"integer","minimum":0}
                }
            },
            "annotations":tool_annotations("Search",true,false,true,false)
        }),
        execute,
    ]
}

/// Check a gateway call against its advertised schema. A misspelled `dry_run` or `arguments`
/// would otherwise run a real change, or run it on the default portfolio.
fn check_gateway_call(tool: &str, args: &Map<String, Value>) -> Result<(), String> {
    static SCHEMAS: OnceLock<HashMap<String, Value>> = OnceLock::new();
    let schemas = SCHEMAS.get_or_init(|| {
        gateway_tool_definitions(false)
            .into_iter()
            .filter_map(|def| {
                Some((
                    def["name"].as_str()?.to_string(),
                    def["inputSchema"].clone(),
                ))
            })
            .collect()
    });
    match schemas.get(tool) {
        Some(schema) => check_fields(schema, args, tool),
        None => Ok(()),
    }
}

fn check_fields(schema: &Value, sent: &Map<String, Value>, path: &str) -> Result<(), String> {
    // Free-form objects, such as an operation's own arguments, are checked by that operation.
    let Some(known) = schema["properties"].as_object() else {
        return Ok(());
    };
    for (key, value) in sent.iter().filter(|(_, value)| !value.is_null()) {
        let Some(field) = known.get(key) else {
            let accepted = known.keys().map(String::as_str).collect::<Vec<_>>();
            return Err(format!(
                "Unknown field '{key}' in {path}. Accepted: {}.",
                accepted.join(", ")
            ));
        };
        if field["type"] == "boolean" && !value.is_boolean() {
            return Err(format!("'{key}' in {path} must be true or false."));
        }
        if let (Some(choices), Some(choice)) = (field["enum"].as_array(), value.as_str()) {
            let choices: Vec<&str> = choices.iter().filter_map(Value::as_str).collect();
            if !choices
                .iter()
                .any(|c| c.eq_ignore_ascii_case(choice.trim()))
            {
                return Err(format!(
                    "'{key}' in {path} must be one of: {}.",
                    choices.join(", ")
                ));
            }
        }
        match value {
            Value::Object(fields) => check_fields(field, fields, key)?,
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    if let Some(fields) = item.as_object() {
                        check_fields(&field["items"], fields, &format!("{key}[{i}]"))?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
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
    search_text: HashSet<String>,
    required_params: Vec<String>,
    key_params: Vec<String>,
    tags: &'static [&'static str],
    intents: &'static [&'static str],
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

/// Everyday words that point at one operation. Category tags are shared by several
/// operations, so on their own they cannot tell "sell" from "covid" or "today".
fn intent_words(name: &str) -> &'static [&'static str] {
    match name {
        "run_stress_scenario" => &[
            "happens",
            "yen",
            "dollar",
            "oil",
            "war",
            "recession",
            "tariff",
            "tariffs",
            "strengthens",
            "weakens",
            "stagflation",
            "election",
            "geopolitical",
            "scenario",
        ],
        "run_stress_pack" => &[
            "worst",
            "downside",
            "bad",
            "fragile",
            "vulnerable",
            "scorecard",
        ],
        "replay_historical_events" => &[
            "2000",
            "2008",
            "2011",
            "2018",
            "2020",
            "2022",
            "covid",
            "gfc",
            "lehman",
            "dotcom",
            "crash",
            "crisis",
            "past",
            "history",
            "historical",
        ],
        "simulate_what_if" => &["sell", "buy", "trim", "swap", "whatif", "half", "double"],
        "get_mtm_valuation" => &[
            "today",
            "make",
            "lost",
            "gain",
            "gains",
            "worth",
            "yesterday",
        ],
        "get_risk_analytics" => &[
            "diversified",
            "diversification",
            "concentrated",
            "concentration",
            "riskiest",
            "riskier",
            "contributors",
            "correlated",
        ],
        "run_monte_carlo" => &[
            "chance",
            "probability",
            "odds",
            "likely",
            "likelihood",
            "losing",
        ],
        "optimize_portfolio" => &["reduce", "lower", "improve", "safer", "volatility"],
        "manage_transactions" => &[
            "trade",
            "trades",
            "transaction",
            "record",
            "bought",
            "sold",
            "deposit",
            "deposited",
            "withdrew",
        ],
        "get_performance_analytics" => &["dividend", "dividends", "income", "fees", "realized"],
        "delete_portfolio" => &["delete", "remove", "erase"],
        "visualize_analysis" => &["chart", "plot", "graph"],
        _ => &[],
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

/// First sentence of a description, cut at a clause boundary when it runs long.
fn trim_summary(desc: &str) -> String {
    const MAX_CHARS: usize = 165;
    let end = desc
        .match_indices(". ")
        .map(|(i, _)| i)
        .find(|&i| !["e.g", "i.e", "vs"].iter().any(|a| desc[..i].ends_with(a)))
        .unwrap_or(desc.len());
    let sentence = desc[..end].trim().trim_end_matches('.');
    let Some((cut, _)) = sentence.char_indices().nth(MAX_CHARS) else {
        return format!("{sentence}.");
    };
    let mut head = &sentence[..cut];
    let mut at_boundary = false;
    // Drop an aside that would be left open.
    while head.matches('(').count() > head.matches(')').count() {
        head = &head[..head.rfind('(').expect("counted above")];
        at_boundary = true;
    }
    if !at_boundary {
        let clause = [", ", "; ", " — "]
            .iter()
            .filter_map(|sep| head.rfind(sep))
            .max();
        head = &head[..clause.or_else(|| head.rfind(' ')).unwrap_or(head.len())];
    }
    format!("{}.", head.trim_end().trim_end_matches([',', ';', ':']))
}

const DAILY_BRIEF: &str = "workflow:daily_risk_and_stress_brief";
const MC_CHECKUP: &str = "workflow:portfolio_monte_carlo_checkup";

fn recipes() -> &'static [WorkflowRecipe] {
    static RECIPES: OnceLock<Vec<WorkflowRecipe>> = OnceLock::new();
    RECIPES.get_or_init(workflow_recipes)
}

fn workflow_recipes() -> Vec<WorkflowRecipe> {
    vec![
        WorkflowRecipe {
            id: MC_CHECKUP,
            title: "1-Year Fat-Tail Monte Carlo Checkup ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Simulate one year on a saved portfolio with 10,000 Student-t paths.",
            tags: &["monte", "carlo", "mc", "var", "es", "drawdown", "checkup", "simulation"],
            pipeline: json!({
                "steps": [
                    {
                        "id": "mc",
                        "tool": "run_monte_carlo",
                        "arguments": {
                            "portfolio_id": "<portfolio_id>",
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
            id: DAILY_BRIEF,
            title: "Daily Portfolio Risk + 9-Scenario Stress Pack Brief ($0, 1 round-trip)",
            cost: "$0",
            requires_predictive: false,
            requires_personal_wealth: false,
            requires_interactive: false,
            summary: "Current valuation, risk and nine-scenario stress summary for one saved portfolio.",
            tags: &["daily", "review", "risk", "stress", "mtm", "valuation", "brief"],
            pipeline: json!({
                "steps": [
                    { "id": "mtm", "tool": "get_mtm_valuation", "arguments": { "portfolio_id": "<portfolio_id>" },
                      "select": ["scope_label","reporting_currency","as_of_date","nav","daily_pnl","daily_return_pct","cash_balance","coverage","warnings"] },
                    { "id": "risk", "tool": "get_risk_analytics", "arguments": { "portfolio_id": "<portfolio_id>" },
                      "select": ["annualized_vol","var_es","coverage","valuation_unresolved","model_notes"] },
                    { "id": "pack", "tool": "run_stress_pack", "arguments": { "portfolio_id": "<portfolio_id>" },
                      "select": ["stress_pack.portfolio_name","stress_pack.as_of","stress_pack.summary","disclaimer"] }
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
                        "arguments": { "portfolio_key": "us_tech_growth", "target_loss_pct": -0.20 },
                        "select": ["achieved_loss_pct", "mahalanobis_distance", "plausibility_label", "top_drivers", "factor_shocks", "explanation"]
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
                "arguments": { "portfolio_id": "<portfolio_id>", "prompt": "Compare AI Capex Unwind before and after trimming top holding by 10%" },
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
                    { "id": "base", "tool": "run_predictive_stress_baseline", "arguments": { "selector": { "portfolio_key": "us_tech_growth" }, "tier": "preview", "seed": 42 }, "select": ["id", "books[0].book_name", "books[0].baseline.var_99_pct", "books[0].baseline.es_99_pct", "books[0].baseline.max_loss_pct", "books[0].baseline.calibration_notice"] }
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

/// One immutable catalog per combination of the three schema flags. Never retain
/// a request, an origin, a principal or an operation result in these slots.
pub(crate) struct GatewayCatalog {
    definitions: Vec<Value>,
    entries: Vec<CatalogEntry>,
    pub(crate) names: HashSet<String>,
    pub(crate) full_bytes: usize,
    pub(crate) compact_bytes: usize,
    compact_fingerprint: OnceLock<String>,
    full_fingerprint: OnceLock<String>,
}

pub(crate) fn catalog(config: &nami_core::config::Config) -> &'static GatewayCatalog {
    static SLOTS: [OnceLock<GatewayCatalog>; 8] = [const { OnceLock::new() }; 8];
    let key = usize::from(config.predictive_stress_enabled)
        | (usize::from(config.personal_wealth_enabled) << 1)
        | (usize::from(config.interactive_analysis_enabled) << 2);
    SLOTS[key].get_or_init(|| {
        let definitions = crate::mcp::tool_definitions_for_flags(
            config.predictive_stress_enabled,
            config.personal_wealth_enabled,
            config.interactive_analysis_enabled,
        );
        let entries = build_catalog_entries(&definitions);
        let names = entries.iter().map(|e| e.name.clone()).collect();
        let compact_bytes = serde_json::to_vec(&definitions[entries.len()..])
            .expect("tool definitions serialize")
            .len();
        let full_bytes = serde_json::to_vec(&definitions)
            .expect("tool definitions serialize")
            .len();
        GatewayCatalog {
            definitions,
            entries,
            names,
            full_bytes,
            compact_bytes,
            compact_fingerprint: OnceLock::new(),
            full_fingerprint: OnceLock::new(),
        }
    })
}

impl GatewayCatalog {
    pub(crate) fn advertised(&self, mode: McpToolMode) -> &[Value] {
        match mode {
            McpToolMode::Compact => &self.definitions[self.entries.len()..],
            McpToolMode::Full => &self.definitions,
        }
    }

    pub(crate) fn fingerprint(&self, mode: McpToolMode) -> &str {
        let slot = match mode {
            McpToolMode::Compact => &self.compact_fingerprint,
            McpToolMode::Full => &self.full_fingerprint,
        };
        slot.get_or_init(|| crate::mcp::compute_tools_schema_fingerprint(self.advertised(mode)))
    }
}

fn expand_query_tokens(query: &str) -> Vec<String> {
    let raw: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '&'))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .take(32)
        .collect();
    let mut expanded = Vec::with_capacity(raw.len() * 2);
    let mut seen = HashSet::new();
    let mut push = |tok: String| {
        if seen.insert(tok.clone()) {
            expanded.push(tok);
        }
    };
    for (term, alias) in [
        ("モンテカルロ", "run_monte_carlo"),
        ("シミュレーション", "simulation"),
        ("時価", "get_mtm_valuation"),
        ("評価額", "get_mtm_valuation"),
        ("損益", "get_mtm_valuation"),
        ("運用成績", "get_performance_analytics"),
        ("最適化", "optimize_portfolio"),
        ("リバランス", "optimize_portfolio"),
        ("リスク", "risk"),
        ("ストレス", "stress"),
        ("保有銘柄", "get_portfolio"),
        ("ポートフォリオ一覧", "list_portfolios"),
        ("円高", "run_stress_scenario"),
        ("円安", "run_stress_scenario"),
        ("景気後退", "run_stress_scenario"),
        ("暴落", "replay_historical_events"),
        ("危機", "replay_historical_events"),
        ("分散", "get_risk_analytics"),
        ("相関", "get_risk_analytics"),
        ("売ったら", "simulate_what_if"),
        ("買ったら", "simulate_what_if"),
        ("取引", "manage_transactions"),
        ("配当", "get_performance_analytics"),
        ("グラフ", "visualize_analysis"),
        ("チャート", "visualize_analysis"),
        ("純資産", "get_net_worth"),
    ] {
        if query.contains(term) {
            push(alias.to_string());
        }
    }
    for tok in raw {
        let syns: &[&str] = match tok.as_str() {
            "mc" | "montecarlo" | "monte-carlo" => &["monte", "carlo", "simulation"],
            "mtms" | "pnl" | "p&l" | "worth" | "value" | "valuation" => &["mtm"],
            "performance" | "returns" | "performing" => &["performance"],
            "optimise" | "optimization" | "optimizer" => &["optimize"],
            "what-if" | "whatif" => &["simulate_what_if"],
            "sim" | "simulate" | "simulation" => &["monte", "carlo", "whatif", "paths"],
            "cvar" | "tail" | "tailrisk" => &["es", "var", "monte", "carlo", "drawdown"],
            "ruin" | "depletion" | "swr" | "withdrawal" | "retirement" => {
                &["monte", "carlo", "depletion", "cashflow", "wealth"]
            }
            "hedge" | "rebalance" | "allocation" => &["optimize", "frontier", "whatif"],
            "nav" | "mark" | "mtm" | "fx" => &["valuation", "mtm", "currency"],
            "a" | "an" | "my" | "the" | "and" | "or" | "i" | "in" | "on" | "at" | "to" | "me"
            | "of" | "for" | "from" | "with" | "is" | "are" | "am" | "be" | "do" | "does"
            | "did" | "have" | "has" | "would" | "could" | "should" | "can" | "will" | "how"
            | "what" | "which" | "when" | "if" | "it" | "this" | "that" | "much" | "show"
            | "give" | "tell" | "please" => continue,
            "chart" | "plot" | "graph" | "visual" | "visualize" => {
                &["visualize", "analysis", "waterfall", "heatmap"]
            }
            "crisis" | "crash" | "shock" | "tariff" | "inflation" => {
                &["stress", "replay", "scenario", "shocks"]
            }
            "beta" | "factor" | "exposures" => &["profile", "risk", "factors"],
            _ => &[],
        };
        if tok.len() > 4 && tok.ends_with('s') && !tok.ends_with("ss") {
            push(tok[..tok.len() - 1].to_string());
        }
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
        let props = schema.get("properties").and_then(Value::as_object);
        let mut key_params: Vec<String> = props
            .into_iter()
            .flat_map(|p| p.keys())
            .filter(|k| !required_params.contains(k))
            .cloned()
            .collect();
        let priority = [
            "action",
            "portfolio_id",
            "group_id",
            "portfolio_key",
            "selector",
            "reporting_currency",
            "model",
            "goal",
            "execution_mode",
            "mode",
            "num_paths",
            "horizon_weeks",
        ];
        key_params.sort_by_key(|k| {
            priority
                .iter()
                .position(|s| s == k)
                .unwrap_or(priority.len())
        });
        let summary = trim_summary(desc);
        let search_text = std::iter::once(&summary)
            .chain(required_params.iter())
            .chain(key_params.iter())
            .flat_map(|s| s.split(|c: char| !c.is_alphanumeric()))
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        key_params.truncate(6);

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
            summary,
            search_text,
            required_params,
            key_params,
            tags,
            intents: intent_words(name),
            schema,
            annotations,
            example: concise_example(name),
        });
    }
    out
}

fn score_entry(entry: &CatalogEntry, tokens: &[String]) -> usize {
    // Deletion is only ever offered to someone who asked for it.
    if entry.name.starts_with("delete_")
        && !tokens
            .iter()
            .any(|t| *t == entry.name || entry.intents.contains(&t.as_str()))
    {
        return 0;
    }
    tokens
        .iter()
        .map(|tok| {
            let mut score = if entry.name == *tok {
                100
            } else if entry.name.split('_').any(|part| part == tok) {
                // Nearly every request mentions a portfolio, so the word says little.
                if tok.starts_with("portfolio") {
                    3
                } else {
                    10
                }
            } else if tok.len() >= 4 && entry.name.contains(tok) {
                5
            } else {
                0
            };
            if entry.category == tok {
                score += 5;
            }
            if entry.tags.contains(&tok.as_str()) {
                score += 4;
            }
            if entry.intents.contains(&tok.as_str()) {
                score += 12;
            }
            if entry.search_text.contains(tok) {
                score += 2;
            }
            score
        })
        .sum()
}

/// Search never stores caller authorization or origin-dependent resources in the index.
pub fn handle_gateway_search(
    state: &AppState,
    caller: &McpCaller,
    origin: &str,
    args: &Map<String, Value>,
) -> Value {
    if let Err(msg) = check_gateway_call(GATEWAY_SEARCH_TOOL, args) {
        return tool_err(msg);
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.chars().count() > 512 {
        return tool_err("Use at most 512 characters in query.");
    }
    let category = args
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    let zero_cost_only = match args.get("zero_cost_only") {
        Some(Value::Bool(b)) => *b,
        None => false,
        _ => return tool_err("zero_cost_only must be a boolean."),
    };
    let names = parse_string_array(args.get("names"));
    if args.contains_key("names") && (names.is_empty() || names.len() > 25) {
        return tool_err("Supply 1–25 operation names.");
    }
    let detail = args
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or(if names.is_empty() {
            "compact"
        } else {
            "schema"
        });
    if !matches!(detail, "compact" | "schema" | "full") {
        return tool_err("Choose compact, schema or full.");
    }
    let entries = &catalog(&state.config).entries;
    let browse = query.is_empty() || query.eq_ignore_ascii_case("all") || query == "*";
    let mut tokens = if browse {
        vec![]
    } else {
        expand_query_tokens(query)
    };
    let workflow = category == "workflows"
        || (category == "all"
            && names.is_empty()
            && tokens.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "workflow" | "workflows" | "pipeline" | "recipe" | "brief" | "checkup"
                )
            }));
    let resource = category == "resources"
        || (category == "all"
            && names.is_empty()
            && (query.starts_with("nami://")
                || tokens.iter().any(|t| {
                    matches!(t.as_str(), "resource" | "resources" | "uri" | "methodology")
                })));
    let default_limit = if !names.is_empty() {
        names.len()
    } else if browse || workflow || resource {
        8
    } else {
        3
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(default_limit, |n| n.clamp(1, 25) as usize);
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut result =
        json!({"detail": detail, "total_enabled_operations": entries.len(), "operations":[]});
    if browse && names.is_empty() || detail == "full" {
        let mut counts = HashMap::new();
        for e in entries {
            if !zero_cost_only || e.cost == "$0" {
                *counts.entry(e.category).or_insert(0usize) += 1;
            }
        }
        result["categories"] = json!(counts);
    }
    if detail == "full" {
        result["query"] = json!(query);
        result["category"] = json!(category);
        result["origin"] = json!(origin);
    }

    let total;
    if workflow {
        tokens.retain(|t| !matches!(t.as_str(), "workflow" | "workflows" | "pipeline" | "recipe"));
        let mut matches = Vec::new();
        for wf in recipes() {
            if (wf.requires_predictive && !state.config.predictive_stress_enabled)
                || (wf.requires_personal_wealth && !state.config.personal_wealth_enabled)
                || (wf.requires_interactive && !state.config.interactive_analysis_enabled)
                || (zero_cost_only && wf.cost != "$0")
            {
                continue;
            }
            if query.starts_with("workflow:") && !wf.id.eq_ignore_ascii_case(query) {
                continue;
            }
            let title = wf.title.to_ascii_lowercase();
            let score = tokens
                .iter()
                .filter(|t| {
                    wf.tags.contains(&t.as_str())
                        || (t.len() > 2
                            && (wf.id.contains(t.as_str()) || title.contains(t.as_str())))
                })
                .count();
            if tokens.is_empty() || score > 0 {
                matches.push((score, wf));
            }
        }
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        total = matches.len();
        result["workflows"] = Value::Array(
            matches
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(_, wf)| {
                    let mut card = json!({"id":wf.id,"title":wf.title,"cost":wf.cost});
                    if matches!(wf.id, DAILY_BRIEF | MC_CHECKUP) {
                        card["execute"] = json!({"tool":wf.id,"arguments":{"portfolio_id":"<id>"}});
                    }
                    if detail != "compact" || wf.id.eq_ignore_ascii_case(query) {
                        card["nami_execute_example"] = wf.pipeline.clone();
                        card["summary"] = json!(wf.summary);
                    }
                    card
                })
                .collect(),
        );
    } else if resource {
        tokens.retain(|t| !matches!(t.as_str(), "resource" | "resources" | "uri" | "nami"));
        let matches: Vec<_> = crate::mcp::static_resource_definitions_for(
            state.config.personal_wealth_enabled,
            state.config.interactive_analysis_enabled,
            origin,
        )
        .into_iter()
        .filter(|r| {
            let uri = r["uri"].as_str().unwrap_or("");
            if query.starts_with("nami://") {
                return uri.starts_with(query);
            }
            let hay = format!("{uri} {} {}", r["name"], r["description"]).to_ascii_lowercase();
            tokens.is_empty() || tokens.iter().any(|t| hay.contains(t))
        })
        .collect();
        total = matches.len();
        result["resources"] = Value::Array(matches.into_iter().skip(offset).take(limit).map(|r| {
            json!({"uri":r["uri"], "name":r["name"], "summary":trim_summary(r["description"].as_str().unwrap_or(""))})
        }).collect());
    } else {
        let mut matches = Vec::new();
        for e in entries {
            if (zero_cost_only && e.cost != "$0") || (category != "all" && e.category != category) {
                continue;
            }
            let score = if !names.is_empty() {
                let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(&e.name)) else {
                    continue;
                };
                names.len() - i
            } else if browse {
                1
            } else {
                score_entry(e, &tokens)
            };
            if score > 0 {
                matches.push((score, e));
            }
        }
        matches.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        total = matches.len();
        result["operations"] = Value::Array(
            matches
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(_, e)| {
                    let allowed =
                        crate::mcp_wealth::check_tool_scope(caller, &e.name, &Map::new()).is_ok();
                    let mut card = json!({
                        "name":e.name, "cost":e.cost, "read_only":e.read_only,
                        "scope":e.scope, "authorized":allowed, "required_params":e.required_params,
                    });
                    if detail != "schema" {
                        card["summary"] = json!(e.summary);
                        card["category"] = json!(e.category);
                        card["key_params"] = json!(e.key_params);
                    }
                    if detail != "compact" {
                        card["inputSchema"] = e.schema.clone();
                    }
                    if detail == "full" {
                        card["annotations"] = e.annotations.clone();
                        if e.example.as_object().is_some_and(|obj| !obj.is_empty()) {
                            card["example_arguments"] = e.example.clone();
                        }
                    }
                    card
                })
                .collect(),
        );
    }
    if total > offset.saturating_add(limit) {
        result["next_offset"] = json!(offset + limit);
    }
    if total == 0 {
        result["hint"] = json!("No matches. Try a shorter query or browse with query='all'.");
    }
    data_ok(result, None)
}

/// Hosts that render MCP Apps hand `structuredContent` to the widget and only `content` to the
/// model, so the first text block is always the result itself.
fn data_ok(data: Value, prose: Option<String>) -> Value {
    let mut payload = tool_ok(data.to_string(), data);
    if let (Some(prose), Some(blocks)) = (prose, payload["content"].as_array_mut()) {
        blocks.push(json!({"type":"text","text":prose}));
    }
    payload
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
    let Some((head, tail)) = segs.split_first() else {
        return Some(root.clone());
    };
    match head {
        PathSegment::Key(key) if key == "length" => {
            let len = match root {
                Value::Array(items) => items.len(),
                Value::Object(map) => map.len(),
                _ => return None,
            };
            lookup_path(&json!(len), tail)
        }
        PathSegment::Key(key) => lookup_path(root.get(key)?, tail),
        PathSegment::Index(index) => {
            let items = root.as_array()?;
            let pos = if *index < 0 {
                items.len().checked_sub(index.unsigned_abs())?
            } else {
                *index as usize
            };
            lookup_path(items.get(pos)?, tail)
        }
        PathSegment::Slice(lo, hi) => {
            let items = root.as_array()?;
            let end = (*hi).min(items.len());
            let slice = &items[(*lo).min(end)..end];
            if tail.is_empty() {
                Some(Value::Array(slice.to_vec()))
            } else {
                lookup_path(&Value::Array(slice.to_vec()), tail)
            }
        }
    }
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
            if let Some(literal) = trimmed.strip_prefix("$$") {
                return Ok(json!(format!("${literal}")));
            }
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
            if trimmed.starts_with("$$") {
                return Ok(());
            }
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

/// Report a stopped pipeline without hiding the steps that already ran: a caller
/// who only sees the failure would repeat their writes or paid runs.
fn halted_pipeline(
    message: String,
    failed_step: &str,
    completed: &[Value],
    results: Map<String, Value>,
    max_bytes: Option<usize>,
) -> Value {
    if completed.is_empty() {
        return tool_err(message);
    }
    let data = json!({
        "failed_step": failed_step,
        "completed_steps": completed,
        "note": "Completed steps took effect. Do not repeat them when retrying.",
        "results": results,
    });
    let data = match max_bytes {
        Some(budget) => fit_budget(data, budget),
        None => data,
    };
    json!({
        "content": [
            { "type": "text", "text": message },
            { "type": "text", "text": data.to_string() }
        ],
        "structuredContent": data,
        "isError": true
    })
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
            include_text: false,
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
        .unwrap_or(false);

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
                    if k != "warnings" && matches!(v, Value::Array(arr) if arr.len() > 5) {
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

fn serialized_size(value: &Value) -> usize {
    #[derive(Default)]
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter::default();
    serde_json::to_writer(&mut counter, value).expect("JSON values serialize");
    counter.0
}

/// Fields that explain the rest of a result, so they are kept before anything else.
const BUDGET_PRIORITY: [&str; 6] = [
    "has_errors",
    "disclaimer",
    "warnings",
    "scope_label",
    "reporting_currency",
    "as_of_date",
];

/// Largest valid part of `value` that encodes within `budget` bytes. Numbers and strings are kept
/// whole or dropped: never replace a value with an ambiguous partial string.
fn shrink(value: Value, budget: usize) -> Option<Value> {
    if serialized_size(&value) <= budget {
        return Some(value);
    }
    match value {
        Value::Object(map) => {
            let mut fields: Vec<_> = map
                .into_iter()
                .map(|(key, v)| {
                    let overhead = serde_json::to_vec(&key).expect("key serializes").len() + 2;
                    (key, overhead, serialized_size(&v), v)
                })
                .collect();
            // Smallest first keeps the most fields; what is left is shared by the large ones.
            fields
                .sort_by_key(|(key, _, size, _)| (!BUDGET_PRIORITY.contains(&key.as_str()), *size));
            let mut left = budget.checked_sub(2)?;
            let mut out = Map::new();
            let count = fields.len();
            for (i, (key, overhead, size, v)) in fields.into_iter().enumerate() {
                let share = if size + overhead <= left {
                    left
                } else {
                    left / (count - i)
                };
                let Some(room) = share.checked_sub(overhead) else {
                    continue;
                };
                if let Some(kept) = shrink(v, room) {
                    left -= serialized_size(&kept) + overhead;
                    out.insert(key, kept);
                }
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
        Value::Array(items) => {
            let total = items.len();
            let marker = |shown: usize| json!({"_truncated":true, "shown":shown, "total":total});
            let mut left = budget.checked_sub(3 + serialized_size(&marker(total)))?;
            let mut out = Vec::new();
            for item in items {
                let Some(rest) = left.checked_sub(serialized_size(&item) + 1) else {
                    break;
                };
                left = rest;
                out.push(item);
            }
            let shown = out.len();
            out.push(marker(shown));
            (shown > 0).then_some(Value::Array(out))
        }
        _ => None,
    }
}

/// Limit the actual encoded object, including escaped keys, separators and the truncation notice.
fn fit_budget(value: Value, budget: usize) -> Value {
    let len = serialized_size(&value);
    if len <= budget {
        return value;
    }
    let mut trimmed = json!({"_budget_trimmed":true, "original_bytes":len, "max_bytes":budget});
    let room = budget.saturating_sub(serialized_size(&trimmed));
    if let Some(Value::Object(kept)) = shrink(value, room) {
        for (key, v) in kept {
            trimmed
                .as_object_mut()
                .expect("object")
                .entry(key)
                .or_insert(v);
        }
    }
    trimmed
}

/// Field names at the deepest part of a path that does exist.
fn fields_near(root: &Value, segs: &[PathSegment]) -> Vec<String> {
    (0..segs.len())
        .rev()
        .filter_map(|n| {
            if n == 0 {
                Some(root.clone())
            } else {
                lookup_path(root, &segs[..n])
            }
        })
        .find_map(|v| {
            let v = match v {
                Value::Array(items) => items.into_iter().next()?,
                other => other,
            };
            v.as_object().map(|o| o.keys().take(40).cloned().collect())
        })
        .unwrap_or_default()
}

pub(crate) fn apply_projection(raw: &Value, proj: &OutputProjection) -> Value {
    let mut unmatched = Map::new();
    let mut nulls: Vec<String> = Vec::new();
    let mut working = if proj.select.is_empty() {
        Cow::Borrowed(raw)
    } else {
        let mut selected = Map::new();
        for expr in &proj.select {
            let segs = parse_path(expr).unwrap_or_default();
            match lookup_path(raw, &segs).filter(|_| !segs.is_empty()) {
                Some(found) => {
                    selected.insert(expr.clone(), found);
                }
                None => {
                    unmatched.insert(expr.clone(), json!(fields_near(raw, &segs)));
                }
            }
        }
        nulls = selected
            .iter()
            .filter(|(_, v)| v.is_null())
            .map(|(k, _)| k.clone())
            .collect();
        Cow::Owned(Value::Object(selected))
    };
    for expr in &proj.omit {
        if let Ok(segs) = parse_path(expr) {
            if let Some(obj) = working.to_mut().as_object_mut() {
                obj.remove(expr);
            }
            remove_path(working.to_mut(), &segs);
        }
    }
    let mut projected = match proj.mode.as_str() {
        "full" => working.into_owned(),
        "summary" => compact_value(&working, proj.max_items, true),
        _ => compact_value(&working, proj.max_items, false),
    };
    if let Some(out) = projected.as_object_mut() {
        // Compaction drops nulls, but "no value" is the answer to a field asked for by name.
        for key in nulls.into_iter().filter(|k| !proj.omit.contains(k)) {
            out.insert(key, Value::Null);
        }
        if !unmatched.is_empty() {
            out.insert("_unmatched_select".to_string(), Value::Object(unmatched));
        }
    }
    match proj.max_bytes {
        Some(budget) => fit_budget(projected, budget),
        None => projected,
    }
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
        return matches!(tool, DAILY_BRIEF | MC_CHECKUP) || long_running_tools.contains(&tool);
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
    if let Err(msg) = check_gateway_call(GATEWAY_EXECUTE_TOOL, args) {
        return tool_err(msg);
    }
    // Only these two read-only templates can run by id. Require the saved
    // portfolio explicitly, independent of listing order or default changes.
    let expanded;
    let args = match args.get("tool").and_then(Value::as_str) {
        Some(name @ (DAILY_BRIEF | MC_CHECKUP)) => {
            let Some(input) = args.get("arguments").and_then(Value::as_object) else {
                return tool_err("Supply arguments.portfolio_id for this workflow.");
            };
            let Some(id) = input
                .get("portfolio_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('<'))
            else {
                return tool_err("Supply arguments.portfolio_id for this workflow.");
            };
            if input.len() != 1 || args.contains_key("steps") {
                return tool_err("Workflow calls accept only portfolio_id and no steps.");
            }
            let recipe = recipes()
                .iter()
                .find(|r| r.id == name)
                .expect("registered workflow");
            let mut pipeline = args.clone();
            pipeline.remove("tool");
            pipeline.remove("arguments");
            let mut steps = recipe.pipeline["steps"].clone();
            for step in steps.as_array_mut().expect("workflow steps") {
                step["arguments"]["portfolio_id"] = json!(id);
            }
            pipeline.insert("steps".to_string(), steps);
            expanded = pipeline;
            &expanded
        }
        _ => args,
    };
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
        // A single call has no earlier step, so "$NVDA" there is just text.
        if is_pipeline {
            if let Err(ref_err) = validate_ref_syntax(&step.raw_args, &prior_ids, 0) {
                return tool_err(format!("Step '{}' ({}): {ref_err}", step.id, step.tool));
            }
        }
        let empty_obj = Map::new();
        let raw_map = step.raw_args.as_object().unwrap_or(&empty_obj);
        if let Err(msg) = crate::mcp::check_known_arguments(&step.tool, raw_map) {
            return tool_err(format!("Step '{}': {msg}", step.id));
        }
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
        if dry_run {
            plan_rows.push(json!({
                "id": step.id,
                "tool": step.tool,
                "paid_ai": paid,
                "authorized": true,
                "return": step.return_output,
            }));
        }
        prior_ids.insert(step.id.clone());
    }

    if dry_run {
        let all_auth = plan_rows
            .iter()
            .all(|r| r["authorized"].as_bool().unwrap_or(false));
        let any_paid = plan_rows
            .iter()
            .any(|r| r["paid_ai"].as_bool().unwrap_or(false));
        return data_ok(
            json!({
                "dry_run": true,
                "authorized": all_auth,
                "contains_paid_ai": any_paid,
                "steps": plan_rows,
            }),
            None,
        );
    }

    // Execute steps sequentially, caching full structuredContent in RAM for downstream `$step.path`
    let mut step_outputs_full: HashMap<String, Value> = HashMap::with_capacity(steps.len());
    let mut returned_steps: Map<String, Value> = Map::new();
    let mut step_summaries: Vec<String> = Vec::new();
    let mut last_meta: Option<Value> = None;
    let mut any_error = false;
    let mut raw_total_bytes = 0usize;

    let count = steps.len();
    let budget = global_proj.max_bytes;
    let mut completed: Vec<Value> = Vec::new();
    for (idx, step) in steps.into_iter().enumerate() {
        let resolved_val = if !is_pipeline {
            step.raw_args
        } else {
            match resolve_step_references(&step.raw_args, &step_outputs_full, 0) {
                Ok(v) => v,
                Err(err_msg) => {
                    any_error = true;
                    if !continue_on_error {
                        let msg = format!("Step '{}' ({}): {err_msg}", step.id, step.tool);
                        return halted_pipeline(msg, &step.id, &completed, returned_steps, budget);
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
            }
        };
        let Value::Object(resolved_map) = resolved_val else {
            let msg = "Resolved arguments must be an object.".to_string();
            return halted_pipeline(msg, &step.id, &completed, returned_steps, budget);
        };

        // Re-check paid guard AFTER $ref resolution (e.g. if mode/execution_mode came from a prior step)
        if is_pipeline && is_paid_ai_operation(&step.tool, &resolved_map) && !allow_paid_steps {
            let msg = format!(
                "Step '{}' resolved to paid AI operation '{}' inside a multi-step pipeline; set allow_paid_steps=true to proceed.",
                step.id, step.tool
            );
            return halted_pipeline(msg, &step.id, &completed, returned_steps, budget);
        }

        let mut inner_resp = match crate::mcp::dispatch_single_tool(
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
            .unwrap_or("");

        if is_err {
            any_error = true;
            if !continue_on_error {
                let msg = format!("Step '{}' ({}) failed: {inner_text}", step.id, step.tool);
                return halted_pipeline(msg, &step.id, &completed, returned_steps, budget);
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

        completed.push(json!({ "id": step.id, "tool": step.tool }));

        let prose = global_proj.include_text.then(|| {
            let mut cut: String = inner_text.chars().take(1600).collect();
            if cut.len() < inner_text.len() {
                cut.push('…');
            }
            cut
        });

        let raw_structured = if inner_resp.get("structuredContent").is_some() {
            inner_resp["structuredContent"].take()
        } else {
            json!({ "text": inner_text })
        };
        if is_pipeline && global_proj.max_bytes.is_none() {
            raw_total_bytes += serialized_size(&raw_structured);
        }
        if step.return_output {
            if let Some(meta) = inner_resp.get_mut("_meta") {
                last_meta = Some(meta.take());
            }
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
                let mut payload = data_ok(projected, prose);
                if let (Some(meta), Some(obj)) = (last_meta, payload.as_object_mut()) {
                    obj.insert("_meta".to_string(), meta);
                }
                return payload;
            }
            returned_steps.insert(step.id.clone(), projected);
            if let Some(prose) = prose {
                let first_line = prose.lines().next().unwrap_or("ok");
                step_summaries.push(format!("- {} ({}): {first_line}", step.id, step.tool));
            }
        }
        if idx + 1 < count {
            step_outputs_full.insert(step.id, raw_structured);
        }
    }

    let mut final_structured = json!({
        "pipeline_steps": count,
        "returned_steps": returned_steps.len(),
        "has_errors": any_error
    });
    final_structured["results"] = Value::Object(returned_steps);
    if let Some(budget) = global_proj.max_bytes {
        final_structured = fit_budget(final_structured, budget);
    } else {
        let projected_bytes = serialized_size(&final_structured);
        final_structured["_token_efficiency"] = json!({
            "raw_bytes": raw_total_bytes,
            "returned_bytes": projected_bytes,
            "reduction_pct": if raw_total_bytes > 0 && projected_bytes <= raw_total_bytes {
                ((1.0 - projected_bytes as f64 / raw_total_bytes as f64) * 1000.0).round() / 10.0
            } else { 0.0 }
        });
    }

    let prose =
        (global_proj.include_text && !step_summaries.is_empty()).then(|| step_summaries.join("\n"));
    let mut payload = data_ok(final_structured, prose);
    if let (Some(meta), Some(obj)) = (last_meta, payload.as_object_mut()) {
        obj.insert("_meta".to_string(), meta);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_accounts_for_markers_and_escaped_keys() {
        let mut raw = json!({"reporting_currency":"JPY","too_large":"あ".repeat(300)});
        for i in 0..80 {
            raw[format!("{i}\n\"\\名")] = json!(i);
        }
        let result = fit_budget(raw, 512);
        assert_eq!(result["reporting_currency"], "JPY");
        assert_eq!(result["_budget_trimmed"], true);
        assert!(result.to_string().len() <= 512);
        assert!(!result.as_object().unwrap().contains_key("too_large"));
    }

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
