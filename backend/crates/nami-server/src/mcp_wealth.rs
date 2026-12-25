//! Extended Wealth Management MCP tools (14 consolidated domain tools), resources,
//! workflow prompts, and granular OAuth scope checks — all delegating 100% to
//! `crate::wealth_service` so Web UI and MCP share identical calculations and persistence.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::Utc;
use serde_json::{json, Map, Value};

use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::schemas::{PortfolioHoldingsMode, PortfolioOptimizeResponse, SavedPortfolioRecord};
use nami_core::security::{
    SCOPE_ANALYTICS_RUN, SCOPE_MARKET_READ, SCOPE_OPS_ADMIN, SCOPE_OPTIMIZE_RUN,
    SCOPE_PORTFOLIO_ADMIN, SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE, SCOPE_REPORTS_READ,
    SCOPE_SCENARIO_RUN,
};
use nami_core::wealth::{
    InstrumentRecord, PositionRecord, ReverseStressRequest, SavedOptimizationRecord,
    ShareRoundingMode, TagDefinition, TagOverlapMode, TagRuleRecord, TransactionRecord,
    UnifiedPortfolioSelector, WhatIfAction, WhatIfScenarioRecord,
};

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError};
use crate::oauth::McpCaller;
use crate::state::AppState;
use crate::wealth_service::{self, GroupUpsertInput, ReconcileRequestInput};

/// Map every MCP tool name (original 20 + wealth 14 + predictive stress 5) to its required granular OAuth scope.
pub fn required_scope_for_tool(tool_name: &str, args: &Map<String, Value>) -> &'static str {
    if crate::mcp_predictive_stress::is_predictive_stress_tool(tool_name) {
        return crate::mcp_predictive_stress::required_scope_for_predictive_tool(tool_name);
    }
    if crate::mcp_personal_wealth::is_personal_wealth_tool(tool_name) {
        let scopes =
            crate::mcp_personal_wealth::required_scopes_for_personal_wealth_tool(tool_name, args);
        return scopes.last().copied().unwrap_or(SCOPE_PORTFOLIO_READ);
    }
    let action = requested_action(args, "");
    match tool_name {
        "list_portfolios" | "get_portfolio" | "search" | "fetch" => SCOPE_PORTFOLIO_READ,
        "create_portfolio" | "update_portfolio" | "save_portfolio_snapshot" => {
            SCOPE_PORTFOLIO_WRITE
        }
        "delete_portfolio" => SCOPE_PORTFOLIO_ADMIN,
        "list_factors_and_samples" => SCOPE_MARKET_READ,
        "profile_portfolio"
        | "run_stress_pack"
        | "replay_historical_events"
        | "complete_factor_shocks"
        | "compute_horizon_path"
        | "run_monte_carlo"
        | "analyze_by_tags"
        | "get_performance_analytics"
        | "get_risk_analytics"
        | "run_reverse_stress_test" => SCOPE_ANALYTICS_RUN,
        "optimize_portfolio" => SCOPE_OPTIMIZE_RUN,
        "run_stress_scenario"
        | "adjust_scenario_shocks"
        | "run_horizon_scenario"
        | "list_saved_scenarios"
        | "get_saved_scenario" => SCOPE_SCENARIO_RUN,
        "get_mtm_valuation" => SCOPE_MARKET_READ,
        "generate_portfolio_report" => SCOPE_REPORTS_READ,
        "reconcile_portfolio_data" => match action.as_str() {
            "migration_preview" => SCOPE_PORTFOLIO_READ,
            _ => SCOPE_PORTFOLIO_WRITE,
        },
        "manage_positions" => SCOPE_PORTFOLIO_WRITE,
        "manage_portfolio_groups" => match action.as_str() {
            "list" | "get" | "preview" | "list_snapshots" | "compare" => SCOPE_PORTFOLIO_READ,
            "delete" => SCOPE_PORTFOLIO_ADMIN,
            _ => SCOPE_PORTFOLIO_WRITE,
        },
        "manage_tags" | "manage_instruments" | "manage_transactions" => match action.as_str() {
            "list" | "search" | "get" | "list_rules" | "list_proxies" => SCOPE_PORTFOLIO_READ,
            "delete" | "delete_rule" | "delete_custom" => SCOPE_PORTFOLIO_ADMIN,
            _ => SCOPE_PORTFOLIO_WRITE,
        },
        "manage_optimizations" => match action.as_str() {
            "list" | "get" | "drift" | "compare" => SCOPE_ANALYTICS_RUN,
            _ => SCOPE_OPTIMIZE_RUN,
        },
        "simulate_what_if" => SCOPE_ANALYTICS_RUN,
        _ => SCOPE_OPS_ADMIN,
    }
}

pub fn check_tool_scope(
    caller: &McpCaller,
    tool_name: &str,
    args: &Map<String, Value>,
) -> Result<(), String> {
    // Gateway meta-tools (`nami_search`, `nami_execute`) are accessible to any authenticated
    // Bearer caller; `nami_search` annotates authorization per operation and `nami_execute`
    // enforces `check_tool_scope` on EVERY executed step fail-closed.
    if crate::mcp_gateway::is_gateway_tool(tool_name) {
        return Ok(());
    }
    if crate::mcp_personal_wealth::is_personal_wealth_tool(tool_name) {
        return crate::mcp_personal_wealth::check_personal_wealth_scope(caller, tool_name, args);
    }
    if let Some(needed) = crate::mcp_analysis::required_scope(tool_name) {
        check_saved_book_scope(caller, tool_name, args)?;
        if !caller.has_scope(needed) {
            return Err(format!(
                "Insufficient OAuth scope: tool '{tool_name}' requires '{needed}'."
            ));
        }
        // Paid Gemini review modes inside interactive analysis require `scenario:run`
        // so analytics-only OAuth tokens cannot trigger billable LLM inference.
        let is_paid_analysis_mode = match tool_name {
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
        };
        if is_paid_analysis_mode && !caller.has_scope(SCOPE_SCENARIO_RUN) {
            return Err(format!(
                "Insufficient OAuth scope: paid Gemini mode on '{tool_name}' requires '{SCOPE_SCENARIO_RUN}'."
            ));
        }
        return Ok(());
    }
    // Saving an optimized book creates a portfolio, whichever tool does it.
    let creates_portfolio = tool_name == "optimize_portfolio"
        && args
            .get("save_as_portfolio_name")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || tool_name == "manage_optimizations" && requested_action(args, "") == "save_target";
    if creates_portfolio && !caller.has_scope(SCOPE_PORTFOLIO_WRITE) {
        return Err(format!(
            "Insufficient OAuth scope: saving a portfolio through '{tool_name}' requires '{SCOPE_PORTFOLIO_WRITE}'."
        ));
    }
    if matches!(tool_name, "simulate_what_if" | "manage_optimizations") {
        let action = requested_action(args, "");
        let stored = match action.as_str() {
            "save" => Some(SCOPE_PORTFOLIO_WRITE),
            "delete" => Some(SCOPE_PORTFOLIO_ADMIN),
            _ => None,
        };
        if let Some(needed) = stored.filter(|needed| !caller.has_scope(needed)) {
            return Err(format!(
                "Insufficient OAuth scope: '{action}' on '{tool_name}' requires '{needed}'."
            ));
        }
    }
    check_saved_book_scope(caller, tool_name, args)?;
    let needed = required_scope_for_tool(tool_name, args);
    if caller.has_scope(needed) {
        Ok(())
    } else {
        Err(format!(
            "Insufficient OAuth scope for tool '{tool_name}': requires '{needed}' (granted '{}').",
            caller.scope
        ))
    }
}

/// Saved books are private whichever tool reads them, so a token limited to analytics or
/// market data cannot reach one by naming it or by leaving the portfolio out.
fn check_saved_book_scope(
    caller: &McpCaller,
    tool_name: &str,
    args: &Map<String, Value>,
) -> Result<(), String> {
    if caller.has_scope(SCOPE_PORTFOLIO_READ) {
        return Ok(());
    }
    let only_saved = matches!(
        tool_name,
        "analyze_by_tags"
            | "get_mtm_valuation"
            | "get_performance_analytics"
            | "get_risk_analytics"
            | "run_reverse_stress_test"
            | "simulate_what_if"
            | "generate_portfolio_report"
    );
    // These fall back to the admin's default book when the caller names none.
    let has_default = matches!(
        tool_name,
        "profile_portfolio"
            | "run_stress_pack"
            | "replay_historical_events"
            | "complete_factor_shocks"
            | "compute_horizon_path"
            | "run_monte_carlo"
            | "optimize_portfolio"
            | "run_stress_scenario"
            | "run_horizon_scenario"
    );
    match named_book(args) {
        NamedBook::Public if !only_saved => Ok(()),
        NamedBook::None if !only_saved && !has_default => Ok(()),
        NamedBook::None if has_default => Err(format!(
            "Insufficient OAuth scope: '{tool_name}' without a portfolio uses the saved default book, which requires '{SCOPE_PORTFOLIO_READ}'. Send a sample portfolio_key or portfolio_holdings instead."
        )),
        _ => Err(format!(
            "Insufficient OAuth scope: reading a saved book through '{tool_name}' requires '{SCOPE_PORTFOLIO_READ}'."
        )),
    }
}

#[derive(PartialEq)]
enum NamedBook {
    None,
    Public,
    Saved,
}

/// Whether an argument carries a value; an empty text, list or object counts as left out.
pub(crate) fn was_sent(args: &Map<String, Value>, key: &str) -> bool {
    match args.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(_) => true,
    }
}

fn named_book(args: &Map<String, Value>) -> NamedBook {
    let sent = |key: &str| was_sent(args, key);
    let nested = ["selector", "selectors"]
        .into_iter()
        .flat_map(|key| match args.get(key) {
            Some(Value::Object(one)) => vec![one],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_object).collect(),
            _ => Vec::new(),
        });
    let saved_key = args
        .get("portfolio_key")
        .and_then(Value::as_str)
        .is_some_and(|key| {
            let key = key.trim().to_ascii_lowercase();
            key.starts_with("saved:") || key.starts_with("group:")
        });
    let saved_id = [
        "portfolio_id",
        "group_id",
        "portfolio_ids",
        "dynamic_group_id",
        "tag_filter",
        "position_ids",
        "snapshot_id",
    ]
    .into_iter()
    .any(sent);
    if saved_key || saved_id || nested.map(named_book).any(|b| b == NamedBook::Saved) {
        return NamedBook::Saved;
    }
    if [
        "portfolio_holdings",
        "position_quantities",
        "positions",
        "portfolio_key",
    ]
    .into_iter()
    .any(sent)
    {
        return NamedBook::Public;
    }
    // On its own a name is looked up among saved books first.
    if sent("portfolio_name") {
        return NamedBook::Saved;
    }
    NamedBook::None
}

/// The action in the form the tools match on; `check_known_arguments` has already refused
/// one that is missing or not listed.
fn requested_action(args: &Map<String, Value>, default: &str) -> String {
    args.get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .unwrap_or(default)
        .to_ascii_lowercase()
}

use crate::mcp_common::tool_annotations;

fn unified_selector_schema_props() -> Value {
    json!({
        "portfolio_id": { "type": "string", "description": "Saved portfolio ID." },
        "group_id": { "type": "string", "description": "Saved static or dynamic portfolio group ID." },
        "portfolio_ids": { "type": "array", "items": { "type": "string" }, "description": "Combine multiple saved portfolio IDs without duplication." },
        "dynamic_group_id": { "type": "string", "description": "Alias for dynamic group ID." },
        "tag_filter": { "type": "object", "description": "Boolean TagFilterExpr AST (and/or/not/has_tag/asset_class_in/currency_in/owner_in/tax_wrapper_in/liquidity_in/untagged)." },
        "position_ids": { "type": "array", "items": { "type": "string" } },
        "snapshot_id": { "type": "string" },
        "portfolio_key": { "type": "string" },
        "portfolio_holdings": { "type": "object", "additionalProperties": { "type": "number" } },
        "portfolio_name": { "type": "string" },
        "reporting_currency": { "type": "string", "enum": ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] },
        "as_of_date": { "type": "string", "description": "YYYY-MM-DD valuation date." },
        "include_proxies": { "type": "boolean", "default": true }
    })
}

/// 14 consolidated wealth-management tool definitions appended to `mcp::tool_definitions()`.
pub fn wealth_tool_definitions() -> Vec<Value> {
    let sel = unified_selector_schema_props();
    vec![
        json!({
            "name": "manage_positions",
            "description": "Manage actual multi-asset positions inside a saved portfolio (shares, Japanese mutual fund units per 10,000, crypto quantities, multicurrency cash, manually valued pensions/assets, liabilities) plus portfolio duplicate/archive/restore without re-uploading.",
            "inputSchema": {
                "type": "object",
                "required": ["action", "portfolio_id"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["add", "update", "remove", "bulk_update", "update_quantity", "update_valuation", "duplicate_portfolio", "archive_portfolio", "restore_portfolio"]
                    },
                    "portfolio_id": { "type": "string" },
                    "position_id": { "type": "string" },
                    "position": { "type": "object", "description": "Position fields. update changes only the fields sent and needs position_id; add needs ticker, instrument_name or instrument_id." },
                    "positions": { "type": "array", "items": { "type": "object" }, "description": "Positions for bulk_update. Rows with a known position_id change only the fields sent; others are added." },
                    "quantity": { "type": "number", "description": "New quantity for update_quantity." },
                    "manual_price": { "type": "number", "description": "Manual unit price for update_valuation." },
                    "manual_market_value": { "type": "number", "description": "Manual total market value for update_valuation." },
                    "new_name": { "type": "string", "description": "Optional name for duplicate_portfolio." }
                }
            },
            "annotations": tool_annotations("Manage Multi-Asset Positions & Lifecycle", false, false, false, false),
        }),
        json!({
            "name": "manage_portfolio_groups",
            "description": "Create, update, delete, preview, snapshot, and compare first-class Portfolio Groups (static nested hierarchies referencing live portfolios without duplicating holdings, or dynamic Boolean tag-rule groups).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "get", "create", "update", "delete", "preview", "save_snapshot", "list_snapshots", "compare"]
                    },
                    "group_id": { "type": "string" },
                    "group": { "type": "object", "description": "GroupUpsertInput payload for create/update/preview (name, kind: 'static'|'dynamic', member_portfolio_ids, member_group_ids, excluded_portfolio_ids, dynamic_rule, reporting_currency, benchmark, tags, is_default)." },
                    "notes": { "type": "string" },
                    "selectors": { "type": "array", "items": { "type": "object" }, "description": "List of portfolio/group selectors for compare." }
                }
            },
            "annotations": tool_annotations("Manage Portfolio Groups", false, false, false, false),
        }),
        json!({
            "name": "manage_tags",
            "description": "Manage structured/free-form tags (Owner, Account, Geography, TaxTreatment, Theme, Strategy, Liquidity, Risk), auto-classification TagRules, tag merging, and bulk position tagging.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "create", "update", "delete", "merge", "bulk_assign", "list_rules", "save_rule", "delete_rule"]
                    },
                    "tag_id": { "type": "string" },
                    "tag": { "type": "object", "description": "create needs name; optional category, color, parent_tag, description. update needs id (or tag_id) and changes only the fields sent." },
                    "source_tag": { "type": "string" },
                    "target_tag": { "type": "string" },
                    "portfolio_id": { "type": "string" },
                    "position_ids": { "type": "array", "items": { "type": "string" } },
                    "add_tags": { "type": "array", "items": { "type": "string" } },
                    "remove_tags": { "type": "array", "items": { "type": "string" } },
                    "rule_id": { "type": "string" },
                    "rule": { "type": "object", "description": "name, condition (a tag filter expression) and assign_tags; optional enabled. Send id (or rule_id) to replace a rule." }
                }
            },
            "annotations": tool_annotations("Manage Tags & Classification Rules", false, false, false, false),
        }),
        json!({
            "name": "analyze_by_tags",
            "description": "Analyze portfolio or group exposure, daily P&L, and unrealized P&L grouped by arbitrary tags with explicit overlap handling ('unique_consolidated', 'overlapping_thematic', 'mutually_exclusive', 'fractional') and untagged position detection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "object", "properties": sel },
                    "mode": { "type": "string", "enum": ["unique_consolidated", "overlapping_thematic", "mutually_exclusive", "fractional"], "default": "overlapping_thematic" },
                    "category_prefix": { "type": "string", "description": "Optional category prefix filter (e.g. 'theme', 'owner', 'tax')." }
                }
            },
            "annotations": tool_annotations("Analyze Exposure by Tags", true, false, true, false),
        }),
        json!({
            "name": "get_mtm_valuation",
            "description": "Compute full multicurrency mark-to-market valuation (USD, JPY, SGD, HKD, EUR, GBP, CAD, AUD, CHF) for any saved portfolio, group, dynamic tag slice, or consolidated household: returns NAV, gross assets, liabilities, cash vs invested, daily local+FX P&L decomposition, unrealized/realized P&L, liquidity breakdown, pricing/risk coverage, and allocation breakdowns.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "portfolio_ids": { "type": "array", "items": { "type": "string" } },
                    "dynamic_group_id": { "type": "string" },
                    "tag_filter": { "type": "object" },
                    "reporting_currency": { "type": "string", "enum": ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] },
                    "as_of_date": { "type": "string" },
                    "include_proxies": { "type": "boolean", "default": true },
                    "manual_fx_usd_per_unit": { "type": "object", "additionalProperties": { "type": "number" }, "description": "Optional manual FX overrides (USD per 1 unit of currency, e.g. JPY: 0.00667)." }
                }
            },
            "annotations": tool_annotations("Get Multicurrency MTM Valuation", true, false, true, false),
        }),
        json!({
            "name": "manage_instruments",
            "description": "Search and manage the persistent instrument registry & analytical risk proxy mappings (Rakuten Plus All Country/S&P 500/Balance/USD MMF, DC Foreign Equity Index Open, Tawara Nikkei 225, BTC, ETH, Stader ETHx, multicurrency cash, and custom user proxies).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "search", "get", "upsert_custom", "delete_custom"] },
                    "query": { "type": "string" },
                    "instrument_id": { "type": "string" },
                    "instrument": { "type": "object", "description": "For upsert_custom: instrument_id and name; optional ticker, aliases, isin, exchange, asset_class and risk proxy fields." }
                }
            },
            "annotations": tool_annotations("Manage Instruments & Risk Proxies", false, false, false, false),
        }),
        json!({
            "name": "manage_transactions",
            "description": "List, record, batch-import (with idempotency keys), or delete portfolio transactions (buy, sell, deposit, withdrawal, transfer, dividend, interest, fee, tax, split, corporate_action, fx_conversion).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "record", "import", "delete"] },
                    "portfolio_id": { "type": "string" },
                    "transaction_id": { "type": "string" },
                    "transaction": { "type": "object", "description": "kind and trade_date (YYYY-MM-DD), plus: ticker, quantity and price (or gross_amount) for buy/sell; gross_amount for deposit, withdrawal, dividend, interest, fee, tax; the ratio in quantity for split. Optional: currency (default USD), fx_rate_to_usd, fee, tax, account, notes, idempotency_key, portfolio_id." },
                    "transactions": { "type": "array", "items": { "type": "object" }, "description": "Rows for import, each shaped like transaction. Nothing is saved if any row is invalid." }
                }
            },
            "annotations": tool_annotations("Manage Transactions Ledger", false, false, false, false),
        }),
        json!({
            "name": "get_performance_analytics",
            "description": "Compute transaction- and snapshot-aware performance analytics: TWR, MWR/XIRR, realized & unrealized P&L, dividend/interest income, fees/taxes, Sharpe/Sortino, max drawdown & recovery days, monthly return heatmap, and multi-dimensional attribution (honestly labeled by data_basis without fabricating missing history).",
            "inputSchema": {
                "type": "object",
                "properties": sel
            },
            "annotations": tool_annotations("Get Performance & Attribution Analytics", true, false, true, false),
        }),
        json!({
            "name": "get_risk_analytics",
            "description": "Compute deep portfolio risk analytics on any portfolio, group, or tag slice: Euler MCTR/CCTR risk contributions, risk-vs-capital scatter data, clustered asset correlation matrix, systematic vs idiosyncratic split, diversification ratio, VaR & Expected Shortfall (95%/99%), HHI/Effective-N concentration, and cross-account overlapping holdings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "portfolio_ids": { "type": "array", "items": { "type": "string" } },
                    "tag_filter": { "type": "object" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "var_horizon_weeks": { "type": "number", "default": 4.0 }
                }
            },
            "annotations": tool_annotations("Get Portfolio Risk Analytics", true, false, true, false),
        }),
        json!({
            "name": "run_reverse_stress_test",
            "description": "Solve a closed-form minimum-Mahalanobis reverse stress test (identifying the most plausible factor shocks causing a specified % or monetary loss + remaining liquid assets), OR compute a multi-book/group Stress Comparison Matrix.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["reverse", "matrix"], "default": "reverse" },
                    "selector": { "type": "object", "properties": sel },
                    "selectors": { "type": "array", "items": { "type": "object" }, "description": "List of selectors when action='matrix'." },
                    "target_loss_pct": { "type": "number", "description": "Target loss decimal, e.g. -0.15 for -15%." },
                    "target_loss_reporting": { "type": "number", "description": "Target monetary loss in reporting currency." },
                    "horizon_weeks": { "type": "number", "default": 4.0 },
                    "allowed_factors": { "type": "array", "items": { "type": "string" } }
                }
            },
            "annotations": tool_annotations("Run Reverse Stress Test or Stress Matrix", true, false, true, false),
        }),
        json!({
            "name": "manage_optimizations",
            "description": "Save, list, inspect, delete, compare optimization runs, track live allocation drift vs saved targets with fresh executable rebalancing share counts, or save an optimization target as a separate hypothetical portfolio (never overwriting actual holdings).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "get", "save", "delete", "drift", "save_target"] },
                    "optimization_id": { "type": "string" },
                    "name": { "type": "string" },
                    "notes": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "response": { "type": "object", "description": "PortfolioOptimizeResponse object to persist." },
                    "share_rounding_mode": { "type": "string", "enum": ["integer", "exchange_lot", "fractional"], "default": "integer" }
                }
            },
            "annotations": tool_annotations("Manage Saved Optimizations & Drift", false, false, false, false),
        }),
        json!({
            "name": "simulate_what_if",
            "description": "Run non-destructive What-If portfolio simulations (buy_shares, sell_shares, set_weight, cashflow, fx_override, price_shock, rebalance_to_target) with instant before-vs-after MTM, cash, volatility, and stress deltas, or save/list What-If scenarios.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["simulate", "list", "get", "save", "delete"], "default": "simulate" },
                    "what_if_id": { "type": "string" },
                    "selector": { "type": "object", "properties": sel },
                    "actions": { "type": "array", "items": { "type": "object" }, "description": "Changes to simulate, each with a type: buy_shares or sell_shares (ticker, shares, optional price_local), set_weight (ticker, weight as a share of NAV), cashflow (amount_reporting, optional currency), fx_override (currency, rate_to_reporting), price_shock (ticker, pct_change as a fraction) or rebalance_to_target (target_weights as shares of traded holdings plus cash; unlisted holdings are sold). Trades are paid from and into cash, so only cashflows, price and FX changes move NAV." },
                    "name": { "type": "string" },
                    "notes": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                }
            },
            "annotations": tool_annotations("Simulate & Manage What-If Scenarios", false, false, false, false),
        }),
        json!({
            "name": "reconcile_portfolio_data",
            "description": "Preview (dry_run=true by default) or apply structured holdings reconciliation from CSV/TSV, Rakuten, FSMOne, Money Forward, crypto balances, or structured connector proposals — or run non-destructive household aggregation/FX-cash migration (action: migration_preview, migration_apply, migration_revert).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["reconcile", "migration_preview", "migration_apply", "migration_revert"], "default": "reconcile", "description": "Default 'reconcile' runs per-portfolio holdings reconciliation (requires portfolio_id). Use migration_preview / migration_apply / migration_revert for household snapshot lineage & legacy FX-cash migration." },
                    "portfolio_id": { "type": "string" },
                    "backup_id": { "type": "string", "description": "Required when action='migration_revert'." },
                    "provider": { "type": "string", "enum": ["csv", "tsv", "rakuten", "fsm_one", "money_forward", "crypto_balance", "manual_proposal"], "default": "manual_proposal" },
                    "raw_text": { "type": "string", "description": "Optional CSV/TSV export text." },
                    "candidates": { "type": "array", "items": { "type": "object" }, "description": "Structured ImportedPositionCandidate list." },
                    "dry_run": { "type": "boolean", "default": true, "description": "Always preview diff first before setting dry_run=false." },
                    "mark_missing_removed": { "type": "boolean", "default": false },
                    "confirm_apply": { "type": "boolean", "default": false, "description": "Explicit confirmation required when applying destructive removals." },
                    "confirm_remove_missing": { "type": "boolean", "default": false, "description": "Explicit confirmation to close absent positions when mark_missing_removed=true and dry_run=false." }
                }
            },
            "annotations": tool_annotations("Reconcile External Portfolio Data", false, false, false, false),
        }),
        json!({
            "name": "generate_portfolio_report",
            "description": "Generate a comprehensive household balance sheet or monthly investment report combining multicurrency MTM valuation, daily P&L local+FX waterfall, liquidity, allocation breakdowns, concentration, risk analytics, stress pack, performance, and chart-ready structured data.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "portfolio_id": { "type": "string" },
                    "group_id": { "type": "string" },
                    "portfolio_ids": { "type": "array", "items": { "type": "string" } },
                    "tag_filter": { "type": "object" },
                    "reporting_currency": { "type": "string", "enum": ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] },
                    "as_of_date": { "type": "string" },
                    "include_risk": { "type": "boolean", "default": true },
                    "include_stress": { "type": "boolean", "default": true }
                }
            },
            "annotations": tool_annotations("Generate Household Balance Sheet & Report", true, false, true, false),
        }),
    ]
}

fn api_err_str(err: ApiError) -> String {
    if let Some(detail) = err.body.get("detail") {
        if let Some(s) = detail.as_str() {
            return s.to_string();
        }
        return detail.to_string();
    }
    format!("Request failed ({})", err.status.as_u16())
}

/// Tools return IDs as `saved:<id>`, so accept that form back.
fn strip_saved_prefixes(selector: &mut Map<String, Value>) {
    let strip = |v: &mut Value| {
        if let Some(id) = v.as_str().and_then(|s| s.trim().strip_prefix("saved:")) {
            *v = json!(id);
        }
    };
    if let Some(v) = selector.get_mut("portfolio_id") {
        strip(v);
    }
    if let Some(Value::Array(ids)) = selector.get_mut("portfolio_ids") {
        ids.iter_mut().for_each(strip);
    }
}

fn parse_selector_from_args(args: &Map<String, Value>) -> Result<UnifiedPortfolioSelector, String> {
    if let Some(sel_val) = args.get("selector") {
        if let Some(sel) = sel_val.as_object() {
            let mut sel = sel.clone();
            strip_saved_prefixes(&mut sel);
            return serde_json::from_value(Value::Object(sel))
                .map_err(|e| format!("Invalid selector: {e}"));
        }
    }
    // Extract recognized selector fields directly from top-level args
    let mut obj = Map::new();
    for key in [
        "portfolio_id",
        "group_id",
        "portfolio_ids",
        "dynamic_group_id",
        "tag_filter",
        "position_ids",
        "snapshot_id",
        "portfolio_key",
        "portfolio_holdings",
        "portfolio_name",
        "reporting_currency",
        "as_of_date",
        "include_proxies",
        "privacy_mode",
    ] {
        if let Some(v) = args.get(key) {
            obj.insert(key.to_string(), v.clone());
        }
    }
    strip_saved_prefixes(&mut obj);
    serde_json::from_value(Value::Object(obj))
        .map_err(|e| format!("Invalid portfolio selector: {e}"))
}

/// Dispatch any of the 14 new wealth-management MCP tools.
/// Returns `Ok(Some((summary_markdown, structured_json)))` if handled, `Ok(None)` if not a wealth tool.
pub async fn dispatch_wealth_tool(
    state: &AppState,
    ctx: &RequestContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Option<(String, Value)>, String> {
    let res = match name {
        "manage_positions" => tool_manage_positions(state, ctx, args).await?,
        "manage_portfolio_groups" => tool_manage_groups(state, ctx, args).await?,
        "manage_tags" => tool_manage_tags(state, ctx, args).await?,
        "analyze_by_tags" => tool_analyze_by_tags(state, args).await?,
        "get_mtm_valuation" => tool_get_mtm_valuation(state, args).await?,
        "manage_instruments" => tool_manage_instruments(state, ctx, args).await?,
        "manage_transactions" => tool_manage_transactions(state, ctx, args).await?,
        "get_performance_analytics" => tool_get_performance(state, args).await?,
        "get_risk_analytics" => tool_get_risk_analytics(state, args).await?,
        "run_reverse_stress_test" => tool_run_reverse_stress(state, args).await?,
        "manage_optimizations" => tool_manage_optimizations(state, ctx, args).await?,
        "simulate_what_if" => tool_simulate_what_if(state, ctx, args).await?,
        "reconcile_portfolio_data" => tool_reconcile_portfolio(state, ctx, args).await?,
        "generate_portfolio_report" => tool_generate_report(state, args).await?,
        _ => return Ok(None),
    };
    Ok(Some(res))
}

async fn tool_manage_positions(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    let portfolio_id = args
        .get("portfolio_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing 'portfolio_id'.".to_string())?;

    match action {
        "duplicate_portfolio" => {
            let new_name = args
                .get("new_name")
                .and_then(Value::as_str)
                .map(str::to_string);
            let rec = wealth_service::duplicate_portfolio(state, portfolio_id, new_name, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!(
                    "Duplicated portfolio into **{}** (`{}`). The copy counts as its own book in combined totals; archive it to leave it out.",
                    rec.name, rec.id
                ),
                json!({ "portfolio": rec }),
            ))
        }
        "archive_portfolio" => {
            let rec = wealth_service::set_portfolio_archived(state, portfolio_id, true, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!("Archived portfolio **{}** (`{}`).", rec.name, rec.id),
                json!({ "portfolio": rec }),
            ))
        }
        "restore_portfolio" => {
            let rec = wealth_service::set_portfolio_archived(state, portfolio_id, false, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!("Restored portfolio **{}** (`{}`).", rec.name, rec.id),
                json!({ "portfolio": rec }),
            ))
        }
        "add" | "update" => {
            let mut pos_val = args
                .get("position")
                .cloned()
                .ok_or_else(|| "Missing 'position' object.".to_string())?;
            if let (Some(id), Some(sent)) = (args.get("position_id"), pos_val.as_object_mut()) {
                sent.entry("position_id").or_insert_with(|| id.clone());
            }
            let pos = merged_position(state, portfolio_id, action, pos_val).await?;
            let rec =
                wealth_service::upsert_portfolio_position(state, portfolio_id, pos, Some(ctx))
                    .await
                    .map_err(api_err_str)?;
            Ok((
                format!(
                    "Saved position in **{}** (`{}`); now has {} positions.",
                    rec.name,
                    rec.id,
                    rec.positions.len()
                ),
                json!({ "portfolio": rec }),
            ))
        }
        "bulk_update" => {
            let arr = args
                .get("positions")
                .cloned()
                .ok_or_else(|| "Missing 'positions' array.".to_string())?;
            let Value::Array(items) = arr else {
                return Err("'positions' must be an array.".to_string());
            };
            // Merge every row before the first write so one bad row changes nothing.
            let mut list = Vec::with_capacity(items.len());
            for (i, item) in items.into_iter().enumerate() {
                list.push(
                    merged_position(state, portfolio_id, action, item)
                        .await
                        .map_err(|e| format!("positions[{i}]: {e}"))?,
                );
            }
            let mut last = None;
            for p in list {
                last = Some(
                    wealth_service::upsert_portfolio_position(state, portfolio_id, p, Some(ctx))
                        .await
                        .map_err(api_err_str)?,
                );
            }
            let rec = last.ok_or_else(|| "Provide at least one position.".to_string())?;
            Ok((
                format!(
                    "Bulk-updated positions in **{}** (`{}`); total {} positions.",
                    rec.name,
                    rec.id,
                    rec.positions.len()
                ),
                json!({ "portfolio": rec }),
            ))
        }
        "remove" => {
            let pos_id = args
                .get("position_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'position_id'.".to_string())?;
            let rec =
                wealth_service::remove_portfolio_position(state, portfolio_id, pos_id, Some(ctx))
                    .await
                    .map_err(api_err_str)?;
            Ok((
                format!("Removed position `{pos_id}` from **{}**.", rec.name),
                json!({ "portfolio": rec }),
            ))
        }
        "update_quantity" | "update_valuation" => {
            let pos_id = args
                .get("position_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'position_id'.".to_string())?;
            let pf = state
                .store
                .get_portfolio(portfolio_id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?
                .ok_or_else(|| format!("Portfolio '{portfolio_id}' not found."))?;
            let positions = nami_core::wealth::effective_positions_for_portfolio(&pf);
            let mut target = positions
                .into_iter()
                .find(|p| p.position_id == pos_id)
                .ok_or_else(|| format!("Position '{pos_id}' not found."))?;
            let quantity = finite_number(args, "quantity")?;
            let manual_price = finite_number(args, "manual_price")?;
            let manual_market_value = finite_number(args, "manual_market_value")?;
            if quantity.is_none() && manual_price.is_none() && manual_market_value.is_none() {
                return Err(format!(
                    "{action} needs a number in 'quantity', 'manual_price' or 'manual_market_value'."
                ));
            }
            if let Some(q) = quantity {
                target.quantity = q;
            }
            if let Some(mp) = manual_price {
                target.manual_price = Some(mp);
                target.valuation_method = nami_core::wealth::ValuationMethod::ManualPrice;
            }
            if let Some(mv) = manual_market_value {
                target.manual_market_value = Some(mv);
                target.valuation_method = nami_core::wealth::ValuationMethod::ManualTotal;
            }
            let rec =
                wealth_service::upsert_portfolio_position(state, portfolio_id, target, Some(ctx))
                    .await
                    .map_err(api_err_str)?;
            Ok((
                format!("Updated position `{pos_id}` in **{}**.", rec.name),
                json!({ "portfolio": rec }),
            ))
        }
        other => Err(format!("Unsupported manage_positions action '{other}'.")),
    }
}

/// Read a transaction, filling the record fields only the server can know.
fn parse_transaction(
    mut sent: Value,
    args: &Map<String, Value>,
) -> Result<TransactionRecord, String> {
    if let Some(fields) = sent.as_object_mut() {
        fields.entry("id").or_insert_with(|| json!(""));
        fields
            .entry("created_at")
            .or_insert_with(|| json!(Utc::now()));
        if let Some(portfolio_id) = args.get("portfolio_id") {
            fields
                .entry("portfolio_id")
                .or_insert_with(|| portfolio_id.clone());
        }
    }
    let record: TransactionRecord =
        serde_json::from_value(sent).map_err(|e| format!("Invalid transaction: {e}"))?;
    wealth_service::check_transaction(&record)?;
    Ok(record)
}

/// Saving replaces the whole tag, so keep the stored value of every field not sent.
async fn overlay_stored_tag(state: &AppState, sent: &mut Map<String, Value>) -> Result<(), String> {
    let id = sent.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let stored = state
        .store
        .list_tags()
        .await
        .map_err(|e| api_err_str(map_store_error(e)))?
        .into_iter()
        .find(|tag| tag.id == id)
        .ok_or_else(|| format!("Tag '{id}' not found; use action 'create' for a new tag."))?;
    if let Ok(Value::Object(fields)) = serde_json::to_value(stored) {
        for (key, value) in fields {
            sent.entry(key).or_insert(value);
        }
    }
    Ok(())
}

fn finite_number(args: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a number.")),
    }
}

/// Overlay the sent fields on the stored position. The storage layer replaces the
/// whole record, so an "update" that names only `tags` would otherwise erase the rest.
async fn merged_position(
    state: &AppState,
    portfolio_id: &str,
    action: &str,
    sent: Value,
) -> Result<PositionRecord, String> {
    let Value::Object(sent) = sent else {
        return Err("Each position must be an object.".to_string());
    };
    let position_id = sent
        .get("position_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let stored = if position_id.is_empty() {
        None
    } else {
        let portfolio = state
            .store
            .get_portfolio(portfolio_id)
            .await
            .map_err(|e| api_err_str(map_store_error(e)))?
            .ok_or_else(|| format!("Portfolio '{portfolio_id}' not found."))?;
        nami_core::wealth::effective_positions_for_portfolio(&portfolio)
            .into_iter()
            .find(|p| p.position_id == position_id)
    };
    if action == "update" && stored.is_none() {
        return Err(if position_id.is_empty() {
            "update needs 'position.position_id'; use action 'add' for a new position.".to_string()
        } else {
            format!("Position '{position_id}' not found; use action 'add' for a new position.")
        });
    }
    let merged = match stored {
        Some(record) => {
            let Ok(Value::Object(mut base)) = serde_json::to_value(record) else {
                return Err("Stored position could not be read.".to_string());
            };
            base.extend(sent);
            base
        }
        None => sent,
    };
    parse_position(merged)
}

/// Read a position, taking what the caller left out from its ticker. Without this a
/// Tokyo listing sent with no currency would have its yen price counted as dollars.
pub(crate) fn parse_position(mut sent: Map<String, Value>) -> Result<PositionRecord, String> {
    sent.entry("position_id").or_insert_with(|| json!(""));
    let ticker = sent.get("ticker").and_then(Value::as_str).unwrap_or("");
    if !ticker.trim().is_empty() {
        let typical = PositionRecord::from_legacy_entry(
            "",
            ticker,
            0.0,
            PortfolioHoldingsMode::Shares,
            None,
            None,
            Utc::now(),
        );
        sent.entry("currency")
            .or_insert_with(|| json!(typical.currency));
        if !sent.contains_key("asset_class") {
            sent.insert("asset_class".to_string(), json!(typical.asset_class));
            sent.entry("input_mode")
                .or_insert_with(|| json!(typical.input_mode));
        }
    }
    let position: PositionRecord = serde_json::from_value(Value::Object(sent))
        .map_err(|e| format!("Invalid position: {e}"))?;
    let named = [&position.ticker, &position.instrument_name]
        .iter()
        .any(|s| !s.trim().is_empty())
        || position
            .instrument_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if !named {
        return Err(
            "A position needs a 'ticker', 'instrument_name' or 'instrument_id'.".to_string(),
        );
    }
    Ok(position)
}

async fn tool_manage_groups(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    match action {
        "list" => {
            let groups = state
                .store
                .list_groups()
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            let mut md = format!("### Portfolio Groups ({})\n", groups.len());
            for g in &groups {
                let _ = writeln!(
                    md,
                    "- **{}** (`{}`) — {:?}, reporting {}, {} portfolios, {} nested groups",
                    g.name,
                    g.id,
                    g.kind,
                    g.reporting_currency,
                    g.member_portfolio_ids.len(),
                    g.member_group_ids.len()
                );
            }
            Ok((md, json!({ "groups": groups })))
        }
        "get" => {
            let gid = args
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'group_id'.".to_string())?;
            let g = state
                .store
                .get_group(gid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?
                .ok_or_else(|| format!("Portfolio group '{gid}' not found."))?;
            Ok((
                format!("### Portfolio Group: **{}** (`{}`)", g.name, g.id),
                json!({ "group": g }),
            ))
        }
        "create" => {
            let gval = args
                .get("group")
                .cloned()
                .ok_or_else(|| "Missing 'group' object.".to_string())?;
            let input: GroupUpsertInput =
                serde_json::from_value(gval).map_err(|e| format!("Invalid group input: {e}"))?;
            let rec = wealth_service::create_portfolio_group(state, input, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!("Created portfolio group **{}** (`{}`).", rec.name, rec.id),
                json!({ "group": rec }),
            ))
        }
        "update" => {
            let gid = args
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'group_id'.".to_string())?;
            let gval = args
                .get("group")
                .cloned()
                .ok_or_else(|| "Missing 'group' object.".to_string())?;
            let input: GroupUpsertInput =
                serde_json::from_value(gval).map_err(|e| format!("Invalid group input: {e}"))?;
            let rec = wealth_service::update_portfolio_group(state, gid, input, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!("Updated portfolio group **{}** (`{}`).", rec.name, rec.id),
                json!({ "group": rec }),
            ))
        }
        "delete" => {
            let gid = args
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'group_id'.".to_string())?;
            let snaps = state
                .store
                .delete_group(gid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            state
                .audit(
                    "group.delete",
                    "portfolio_group",
                    Some(gid.to_string()),
                    Some(ctx),
                )
                .await;
            Ok((
                format!("Deleted portfolio group `{gid}` ({snaps} snapshots removed)."),
                json!({ "deleted": gid, "deleted_snapshots": snaps }),
            ))
        }
        "preview" => {
            let gval = args
                .get("group")
                .cloned()
                .ok_or_else(|| "Missing 'group' object.".to_string())?;
            let input: GroupUpsertInput =
                serde_json::from_value(gval).map_err(|e| format!("Invalid group input: {e}"))?;
            let sel = match input.kind {
                nami_core::wealth::PortfolioGroupKind::Static => {
                    let all_groups = state
                        .store
                        .list_groups()
                        .await
                        .map_err(|e| api_err_str(map_store_error(e)))?;
                    let temp = nami_core::wealth::PortfolioGroupRecord {
                        id: "__preview__".to_string(),
                        name: input.name.clone(),
                        description: input.description,
                        kind: input.kind,
                        member_portfolio_ids: input.member_portfolio_ids,
                        member_group_ids: input.member_group_ids,
                        excluded_portfolio_ids: input.excluded_portfolio_ids,
                        dynamic_rule: None,
                        benchmark: input.benchmark,
                        reporting_currency: input
                            .reporting_currency
                            .clone()
                            .unwrap_or_else(|| "USD".to_string()),
                        objectives: String::new(),
                        risk_limits: indexmap::IndexMap::new(),
                        tags: input.tags,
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
                        portfolio_name: Some(input.name),
                        reporting_currency: input.reporting_currency,
                        include_proxies: true,
                        ..Default::default()
                    }
                }
                nami_core::wealth::PortfolioGroupKind::Dynamic => UnifiedPortfolioSelector {
                    tag_filter: input.dynamic_rule,
                    portfolio_name: Some(input.name),
                    reporting_currency: input.reporting_currency,
                    include_proxies: true,
                    ..Default::default()
                },
            };
            let (_, val) = wealth_service::evaluate_selector_mtm(state, &sel, HashMap::new())
                .await
                .map_err(api_err_str)?;
            Ok((
                format!(
                    "Preview **{}**: NAV {:.2} {} across {} positions ({} portfolios).",
                    val.scope_label,
                    val.nav,
                    val.reporting_currency,
                    val.positions.len(),
                    val.member_portfolio_ids.len()
                ),
                serde_json::to_value(&val).map_err(|e| e.to_string())?,
            ))
        }
        "save_snapshot" => {
            let gid = args
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'group_id'.".to_string())?;
            let notes = args
                .get("notes")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let snap = wealth_service::save_group_snapshot_now(state, gid, notes, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!(
                    "Saved group snapshot `{}` ({}) — NAV {:.2} {}.",
                    snap.id, snap.as_of_date, snap.nav, snap.reporting_currency
                ),
                json!({ "snapshot": snap }),
            ))
        }
        "list_snapshots" => {
            let gid = args
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'group_id'.".to_string())?;
            let snaps = state
                .store
                .list_group_snapshots(gid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Found {} snapshot(s) for group `{gid}`.", snaps.len()),
                json!({ "snapshots": snaps }),
            ))
        }
        "compare" => {
            let arr = args
                .get("selectors")
                .cloned()
                .ok_or_else(|| "Missing 'selectors' array.".to_string())?;
            let sels: Vec<UnifiedPortfolioSelector> =
                serde_json::from_value(arr).map_err(|e| format!("Invalid selectors: {e}"))?;
            let mut results = Vec::new();
            let mut md = String::from("### Portfolio / Group Comparison\n");
            for sel in sels.iter().take(10) {
                let (_, val) = wealth_service::evaluate_selector_mtm(state, sel, HashMap::new())
                    .await
                    .map_err(api_err_str)?;
                let _ = writeln!(
                    md,
                    "- **{}**: NAV {:.2} {} · Cash {:.2} · Daily P&L {}",
                    val.scope_label,
                    val.nav,
                    val.reporting_currency,
                    val.cash_balance,
                    val.daily_pnl
                        .map(|d| format!("{d:+.2}"))
                        .unwrap_or_else(|| "n/a".to_string())
                );
                results.push(val);
            }
            Ok((md, json!({ "comparisons": results })))
        }
        other => Err(format!(
            "Unsupported manage_portfolio_groups action '{other}'."
        )),
    }
}

async fn tool_manage_tags(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    match action {
        "list" => {
            let tags = state
                .store
                .list_tags()
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Found {} tag definition(s).", tags.len()),
                json!({
                    "tags": tags,
                    "categories": wealth_service::standard_tag_categories(),
                }),
            ))
        }
        "create" | "update" => {
            let mut val = args
                .get("tag")
                .cloned()
                .ok_or_else(|| "Missing 'tag' object.".to_string())?;
            if let Some(sent) = val.as_object_mut() {
                let id = args.get("tag_id").cloned().unwrap_or_else(|| json!(""));
                sent.entry("id").or_insert(id);
                if action == "update" {
                    overlay_stored_tag(state, sent).await?;
                }
            }
            let mut rec: TagDefinition =
                serde_json::from_value(val).map_err(|e| format!("Invalid tag: {e}"))?;
            if rec.name.trim().is_empty() {
                return Err("A tag needs a 'name'.".to_string());
            }
            rec.updated_at = Utc::now();
            let id = state
                .store
                .save_tag(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = id;
            Ok((
                format!("Saved tag **{}** (`{}`).", rec.name, rec.id),
                json!({ "tag": rec }),
            ))
        }
        "delete" => {
            let tid = args
                .get("tag_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'tag_id'.".to_string())?;
            state
                .store
                .delete_tag(tid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((format!("Deleted tag `{tid}`."), json!({ "deleted": tid })))
        }
        "merge" => {
            let src = args
                .get("source_tag")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'source_tag'.".to_string())?;
            let dst = args
                .get("target_tag")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'target_tag'.".to_string())?;
            let n = wealth_service::merge_tags_across_workspace(state, src, dst, Some(ctx))
                .await
                .map_err(api_err_str)?;
            Ok((
                format!("Merged tag `{src}` into `{dst}` across {n} portfolio(s)."),
                json!({ "merged_from": src, "merged_into": dst, "updated_portfolios": n }),
            ))
        }
        "bulk_assign" => {
            let pid = args
                .get("portfolio_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'portfolio_id'.".to_string())?;
            let pos_ids: Vec<String> = match args.get("position_ids") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'position_ids': {e}"))?,
            };
            let add_tags: Vec<String> = match args.get("add_tags") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'add_tags': {e}"))?,
            };
            let rem_tags: Vec<String> = match args.get("remove_tags") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'remove_tags': {e}"))?,
            };
            let rec = wealth_service::bulk_assign_tags_to_positions(
                state,
                pid,
                &pos_ids,
                &add_tags,
                &rem_tags,
                Some(ctx),
            )
            .await
            .map_err(api_err_str)?;
            Ok((
                format!("Updated tags on portfolio **{}**.", rec.name),
                json!({ "portfolio": rec }),
            ))
        }
        "list_rules" => {
            let rules = state
                .store
                .list_tag_rules()
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Found {} auto-classification tag rule(s).", rules.len()),
                json!({ "rules": rules }),
            ))
        }
        "save_rule" => {
            let mut val = args
                .get("rule")
                .cloned()
                .ok_or_else(|| "Missing 'rule' object.".to_string())?;
            if let Some(sent) = val.as_object_mut() {
                let id = args.get("rule_id").cloned().unwrap_or_else(|| json!(""));
                sent.entry("id").or_insert(id);
            }
            let mut rec: TagRuleRecord =
                serde_json::from_value(val).map_err(|e| format!("Invalid tag rule: {e}"))?;
            rec.updated_at = Utc::now();
            let id = state
                .store
                .save_tag_rule(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = id;
            Ok((
                format!("Saved tag rule **{}** (`{}`).", rec.name, rec.id),
                json!({ "rule": rec }),
            ))
        }
        "delete_rule" => {
            let rid = args
                .get("rule_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'rule_id'.".to_string())?;
            state
                .store
                .delete_tag_rule(rid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Deleted tag rule `{rid}`."),
                json!({ "deleted": rid }),
            ))
        }
        other => Err(format!("Unsupported manage_tags action '{other}'.")),
    }
}

async fn tool_analyze_by_tags(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let sel = parse_selector_from_args(args)?;
    let mode: TagOverlapMode = match args.get("mode") {
        None | Some(Value::Null) => TagOverlapMode::OverlappingThematic,
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("Invalid 'mode': {e}"))?,
    };
    let prefix = args.get("category_prefix").and_then(Value::as_str);
    let resp = wealth_service::analyze_holdings_by_tags(state, &sel, mode, prefix)
        .await
        .map_err(api_err_str)?;
    let mut md = format!(
        "### Tag Exposure — {} ({})\nNAV: {:.2} {} · Untagged positions: {}\n{}\n\n",
        resp.scope_label,
        resp.reporting_currency,
        resp.consolidated_nav,
        resp.reporting_currency,
        resp.untagged_position_count,
        resp.explanation
    );
    for r in resp.rows.iter().take(15) {
        let _ = writeln!(
            md,
            "- **{}**: {:.2} {} ({:.1}%, {} pos, Daily {:+.2})",
            r.tag,
            r.value_reporting,
            resp.reporting_currency,
            r.weight_of_nav * 100.0,
            r.position_count,
            r.daily_pnl_reporting
        );
    }
    Ok((md, serde_json::to_value(&resp).map_err(|e| e.to_string())?))
}

async fn tool_get_mtm_valuation(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let sel = parse_selector_from_args(args)?;
    let manual_fx: HashMap<String, f64> = match args.get("manual_fx_usd_per_unit") {
        None | Some(Value::Null) => HashMap::new(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("Invalid 'manual_fx_usd_per_unit': {e}"))?,
    };
    let (_, val) = wealth_service::evaluate_selector_mtm(state, &sel, manual_fx)
        .await
        .map_err(api_err_str)?;
    let mut md = format!(
        "### MTM Valuation — {} ({}, as of {})\n- **NAV:** {:.2} {}\n- **Gross Assets:** {:.2} · **Liabilities:** {:.2} · **Cash:** {:.2} · **Invested:** {:.2}\n",
        val.scope_label,
        val.reporting_currency,
        val.as_of_date,
        val.nav,
        val.reporting_currency,
        val.gross_assets,
        val.total_liabilities,
        val.cash_balance,
        val.invested_balance
    );
    if let Some(dp) = val.daily_pnl {
        let _ = writeln!(
            md,
            "- **Daily P&L:** {:+.2} {} ({}) · Local {:+.2} / FX {:+.2}",
            dp,
            val.reporting_currency,
            val.daily_return_pct
                .map(|r| format!("{:+.2}%", r * 100.0))
                .unwrap_or_else(|| "n/a".to_string()),
            val.daily_local_pnl.unwrap_or(0.0),
            val.daily_fx_pnl.unwrap_or(0.0)
        );
    }
    let fmt_cov = |v: f64| -> String {
        let p = v * 100.0;
        if p > 0.0 && p < 0.1 {
            "<0.1%".to_string()
        } else {
            format!("{p:.1}%")
        }
    };
    let _ = writeln!(
        md,
        "- **Liquidity:** Immediate native cash {:.2}, Liquid investments {:.2}, Retirement {:.2}\n- **Valued-Row Coverage:** Direct priced {}, Manual {}, Cash par {}, Risk modeled {} (Direct {} + Proxy {}, Unmodeled {})",
        val.liquidity.immediate_cash,
        val.liquidity.liquid_investments,
        val.liquidity.retirement_assets,
        fmt_cov(val.coverage.directly_priced_weight),
        fmt_cov(val.coverage.manually_valued_weight),
        fmt_cov(val.coverage.cash_par_weight),
        fmt_cov(val.coverage.direct_modeled_weight + val.coverage.proxy_modeled_weight),
        fmt_cov(val.coverage.direct_modeled_weight),
        fmt_cov(val.coverage.proxy_modeled_weight),
        fmt_cov(val.coverage.unmodeled_weight),
    );
    if val.valuation_unresolved {
        let _ = writeln!(
            md,
            "- **UNRESOLVED HOUSEHOLD OVERLAP:** {} conflict(s) detected; totals may double-count until lineage is resolved.",
            val.aggregation_conflicts.len()
        );
    }
    if val.coverage.unknown_value_count > 0 || val.coverage.missing_price_count > 0 {
        let missing_tickers: Vec<&str> = val
            .positions
            .iter()
            .filter(|p| p.pricing_status == nami_core::wealth::PricingStatus::Missing)
            .map(|p| p.ticker.as_str())
            .collect();
        let _ = writeln!(
            md,
            "- **Incomplete Household Valuation:** {} unknown-value / {} missing-price position(s) excluded from valued-row weights{}.",
            val.coverage.unknown_value_count,
            val.coverage.missing_price_count,
            if missing_tickers.is_empty() {
                String::new()
            } else {
                format!(" ({})", missing_tickers.join(", "))
            }
        );
    }
    if val.coverage.stale_price_count > 0 {
        let stale_tickers: Vec<&str> = val
            .positions
            .iter()
            .filter(|p| p.pricing_status == nami_core::wealth::PricingStatus::Stale)
            .map(|p| p.ticker.as_str())
            .collect();
        let _ = writeln!(
            md,
            "- **Stale Marks ({}):** {}",
            val.coverage.stale_price_count,
            if stale_tickers.is_empty() {
                "see run manifest".to_string()
            } else {
                stale_tickers.join(", ")
            }
        );
    }
    if let Some(ref m) = val.run_manifest {
        let _ = writeln!(
            md,
            "- **Provenance:** Pricing `{}` · FX `{}` · Basis `{}`",
            m.effective_pricing_date.as_deref().unwrap_or("n/a"),
            m.effective_fx_date.as_deref().unwrap_or("n/a"),
            m.holdings_basis
        );
    }
    for w in &val.warnings {
        let _ = writeln!(md, "- **Warning:** {w}");
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");
    Ok((md, serde_json::to_value(&val).map_err(|e| e.to_string())?))
}

async fn tool_manage_instruments(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    match action {
        "list" | "search" => {
            let mut list = wealth_service::list_merged_instruments(state)
                .await
                .map_err(api_err_str)?;
            if let Some(q) = args.get("query").and_then(Value::as_str) {
                let low = q.trim().to_ascii_lowercase();
                if !low.is_empty() {
                    list.retain(|i| {
                        i.name.to_ascii_lowercase().contains(&low)
                            || i.ticker.to_ascii_lowercase().contains(&low)
                            || i.instrument_id.to_ascii_lowercase().contains(&low)
                            || i.aliases
                                .iter()
                                .any(|a| a.to_ascii_lowercase().contains(&low))
                    });
                }
            }
            Ok((
                format!("Found {} instrument(s) in registry.", list.len()),
                json!({ "instruments": list }),
            ))
        }
        "get" => {
            let id = args
                .get("instrument_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'instrument_id'.".to_string())?;
            let list = wealth_service::list_merged_instruments(state)
                .await
                .map_err(api_err_str)?;
            let inst = list
                .into_iter()
                .find(|i| i.instrument_id == id)
                .ok_or_else(|| format!("Instrument '{id}' not found."))?;
            Ok((
                format!(
                    "### Instrument: **{}** (`{}`)",
                    inst.name, inst.instrument_id
                ),
                json!({ "instrument": inst }),
            ))
        }
        "upsert_custom" => {
            let val = args
                .get("instrument")
                .cloned()
                .ok_or_else(|| "Missing 'instrument' object.".to_string())?;
            let mut rec: InstrumentRecord =
                serde_json::from_value(val).map_err(|e| format!("Invalid instrument: {e}"))?;
            rec.custom = true;
            rec.updated_at = Utc::now();
            let id = state
                .store
                .save_instrument(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.instrument_id = id.clone();
            state
                .audit("instrument.upsert", "instrument", Some(id), Some(ctx))
                .await;
            Ok((
                format!(
                    "Saved custom instrument/proxy **{}** (`{}`).",
                    rec.name, rec.instrument_id
                ),
                json!({ "instrument": rec }),
            ))
        }
        "delete_custom" => {
            let id = args
                .get("instrument_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'instrument_id'.".to_string())?;
            state
                .store
                .delete_instrument(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Deleted custom instrument `{id}`."),
                json!({ "deleted": id }),
            ))
        }
        other => Err(format!("Unsupported manage_instruments action '{other}'.")),
    }
}

async fn tool_manage_transactions(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    match action {
        "list" => {
            let pid = args.get("portfolio_id").and_then(Value::as_str);
            let txs = state
                .store
                .list_transactions(pid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Found {} transaction record(s).", txs.len()),
                json!({ "transactions": txs }),
            ))
        }
        "record" => {
            let val = args
                .get("transaction")
                .cloned()
                .ok_or_else(|| "Missing 'transaction' object.".to_string())?;
            let mut rec = parse_transaction(val, args)?;
            // Honor idempotency_key identically to HTTP route `/api/transactions`
            if let Some(ref key) = rec.idempotency_key {
                let existing = state
                    .store
                    .list_transactions(Some(&rec.portfolio_id))
                    .await
                    .map_err(|e| api_err_str(map_store_error(e)))?;
                if let Some(dup) = existing
                    .into_iter()
                    .find(|e| e.idempotency_key.as_deref() == Some(key.as_str()))
                {
                    return Ok((
                        format!(
                            "Transaction with idempotency_key `{key}` already recorded (`{}`).",
                            dup.id
                        ),
                        json!({ "transaction": dup, "deduplicated": true }),
                    ));
                }
            }
            rec.created_at = Utc::now();
            let id = state
                .store
                .save_transaction(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = id.clone();
            state
                .audit("transaction.create", "transaction", Some(id), Some(ctx))
                .await;
            Ok((
                format!(
                    "Recorded transaction `{}` ({:?} {}).",
                    rec.id, rec.kind, rec.ticker
                ),
                json!({ "transaction": rec }),
            ))
        }
        "import" => {
            let val = args
                .get("transactions")
                .cloned()
                .ok_or_else(|| "Missing 'transactions' array.".to_string())?;
            let Value::Array(rows) = val else {
                return Err("'transactions' must be an array.".to_string());
            };
            // Check every row before the first write so one bad row changes nothing.
            let txs = rows
                .into_iter()
                .enumerate()
                .map(|(i, row)| {
                    parse_transaction(row, args).map_err(|e| format!("transactions[{i}]: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let existing = state
                .store
                .list_transactions(None)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            let mut existing_keys: std::collections::HashSet<String> = existing
                .into_iter()
                .filter_map(|t| t.idempotency_key)
                .collect();
            let mut count = 0_usize;
            let mut skipped = 0_usize;
            for mut rec in txs {
                if let Some(ref k) = rec.idempotency_key {
                    if !existing_keys.insert(k.clone()) {
                        skipped += 1;
                        continue;
                    }
                }
                rec.created_at = Utc::now();
                let _ = state
                    .store
                    .save_transaction(&rec)
                    .await
                    .map_err(|e| api_err_str(map_store_error(e)))?;
                count += 1;
            }
            Ok((
                format!("Imported {count} transaction(s) ({skipped} duplicate(s) skipped)."),
                json!({ "imported": count, "skipped_duplicates": skipped }),
            ))
        }
        "delete" => {
            let tid = args
                .get("transaction_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'transaction_id'.".to_string())?;
            state
                .store
                .delete_transaction(tid)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Deleted transaction `{tid}`."),
                json!({ "deleted": tid }),
            ))
        }
        other => Err(format!("Unsupported manage_transactions action '{other}'.")),
    }
}

async fn tool_get_performance(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let sel = parse_selector_from_args(args)?;
    let resp = wealth_service::compute_selector_performance(state, &sel)
        .await
        .map_err(api_err_str)?;
    let md = format!(
        "### Performance Analytics — {} ({})\n- **Data basis:** `{}` ({})\n- **TWR:** {} · **XIRR/MWR:** {}\n- **Realized P&L:** {:+.2} · **Unrealized P&L:** {} · **Dividends/Interest:** {:.2}/{:.2} · **Fees/Taxes:** {:.2}/{:.2}\n\n_{DISCLAIMER_SHORT}_",
        resp.scope_label,
        resp.reporting_currency,
        resp.data_basis,
        resp.data_basis_note,
        resp.twr_total
            .map(|x| format!("{:+.2}%", x * 100.0))
            .unwrap_or_else(|| "n/a".to_string()),
        resp.mwr_xirr
            .map(|x| format!("{:+.2}%", x * 100.0))
            .unwrap_or_else(|| "n/a".to_string()),
        resp.realized_pnl,
        resp.unrealized_pnl
            .map(|x| format!("{x:+.2}"))
            .unwrap_or_else(|| "n/a".to_string()),
        resp.dividend_income,
        resp.interest_income,
        resp.total_fees,
        resp.total_taxes
    );
    Ok((md, serde_json::to_value(&resp).map_err(|e| e.to_string())?))
}

async fn tool_get_risk_analytics(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let sel = parse_selector_from_args(args)?;
    let var_h = args
        .get("var_horizon_weeks")
        .and_then(Value::as_f64)
        .unwrap_or(4.0);
    let resp = wealth_service::compute_selector_risk(state, &sel, var_h)
        .await
        .map_err(api_err_str)?;
    let fmt_cov = |v: f64| -> String {
        let p = v * 100.0;
        if p > 0.0 && p < 0.1 {
            "<0.1%".to_string()
        } else {
            format!("{p:.1}%")
        }
    };
    let mut md = format!(
        "### Risk Analytics — {} ({})\n- **Annualized Vol:** {:.2}% (Factor {:.2}% / Specific {:.2}%) · **Variance Share:** {:.1}% systematic / {:.1}% idiosyncratic\n- **Diversification Ratio:** {:.2}x · **Effective N (weights / risk):** {:.1} / {:.1}\n- **{:.0}W VaR / ES (95%):** -{:.2}% / -{:.2}% · **(99%):** -{:.2}% / -{:.2}%\n- **Coverage:** Direct modeled {} · Proxy modeled {} · Unmodeled {} · Unknown-value {}\n",
        resp.scope_label,
        resp.reporting_currency,
        resp.annualized_vol * 100.0,
        resp.factor_vol * 100.0,
        resp.specific_vol * 100.0,
        resp.systematic_variance_share * 100.0,
        resp.idiosyncratic_variance_share * 100.0,
        resp.diversification_ratio,
        resp.concentration.effective_n_weights,
        resp.concentration.effective_n_risk,
        resp.var_es.horizon_weeks,
        resp.var_es.var_95_pct * 100.0,
        resp.var_es.es_95_pct * 100.0,
        resp.var_es.var_99_pct * 100.0,
        resp.var_es.es_99_pct * 100.0,
        fmt_cov(resp.coverage.direct_modeled_weight),
        fmt_cov(resp.coverage.proxy_modeled_weight),
        fmt_cov(resp.coverage.unmodeled_weight),
        resp.coverage.unknown_value_count,
    );
    if resp.valuation_unresolved {
        let _ = writeln!(
            md,
            "- **UNRESOLVED HOUSEHOLD OVERLAP:** {} conflict(s) detected.",
            resp.aggregation_conflicts.len()
        );
    }
    if let Some(ref m) = resp.run_manifest {
        let _ = writeln!(
            md,
            "- **Provenance:** Pricing `{}` · FX `{}` · Factor `{}` · Stale/Affected {}",
            m.effective_pricing_date.as_deref().unwrap_or("n/a"),
            m.effective_fx_date.as_deref().unwrap_or("n/a"),
            m.effective_factor_date
                .as_deref()
                .unwrap_or(&resp.as_of_date),
            if m.affected_instruments.is_empty() {
                "none".to_string()
            } else {
                m.affected_instruments
                    .iter()
                    .map(|n| format!("{} ({})", n.ticker, n.status))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
    }
    if !resp.risk_vs_capital.is_empty() {
        let _ = writeln!(
            md,
            "\n**Top Risk Contributors (Risk Share vs Capital Weight):**"
        );
        for p in resp.risk_vs_capital.iter().take(6) {
            let _ = writeln!(
                md,
                "- `{}`: {:.1}% weight -> {:.1}% risk ({:.2}x risk/capital)",
                p.ticker,
                p.weight * 100.0,
                p.risk_contribution_share * 100.0,
                p.risk_to_capital_ratio
            );
        }
    }
    if !resp.overlapping_exposures.is_empty() {
        let _ = writeln!(
            md,
            "\n**Cross-Account Overlapping Holdings:** {}",
            resp.overlapping_exposures.len()
        );
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");
    Ok((md, serde_json::to_value(&resp).map_err(|e| e.to_string())?))
}

async fn tool_run_reverse_stress(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "reverse");
    let action = action.as_str();
    if action == "matrix" {
        let arr = args
            .get("selectors")
            .cloned()
            .ok_or_else(|| "Missing 'selectors' array for matrix.".to_string())?;
        let sels: Vec<UnifiedPortfolioSelector> =
            serde_json::from_value(arr).map_err(|e| format!("Invalid selectors: {e}"))?;
        let rows = wealth_service::compute_stress_comparison_matrix(state, &sels)
            .await
            .map_err(api_err_str)?;
        let mut md = format!("### Stress Comparison Matrix ({} books)\n", rows.len());
        for r in &rows {
            let _ = writeln!(
                md,
                "- **{}** (NAV {:.2} {}): Worst stress {:.2}%, remaining liquid {:.2}",
                r.scope_label,
                r.starting_nav,
                r.reporting_currency,
                r.worst_pnl_pct * 100.0,
                r.remaining_liquid_worst
            );
        }
        return Ok((md, json!({ "rows": rows })));
    }

    let sel = parse_selector_from_args(args)?;
    let req = ReverseStressRequest {
        selector: sel,
        target_loss_pct: args.get("target_loss_pct").and_then(Value::as_f64),
        target_loss_reporting: args.get("target_loss_reporting").and_then(Value::as_f64),
        horizon_weeks: args
            .get("horizon_weeks")
            .and_then(Value::as_f64)
            .unwrap_or(4.0),
        allowed_factors: match args.get("allowed_factors") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("Invalid 'allowed_factors': {e}"))?,
        },
    };
    let resp = wealth_service::run_selector_reverse_stress(state, &req)
        .await
        .map_err(api_err_str)?;
    let md = format!(
        "### Reverse Stress Test — {} ({}, {:.0}W horizon)\n{}\n- **Target / Achieved:** {:+.2}% ({})\n- **Mahalanobis Distance:** {:.2} (`{}`)\n- **Remaining Liquid Assets:** {}\n\n_{DISCLAIMER_SHORT}_",
        resp.scope_label,
        resp.reporting_currency,
        resp.horizon_weeks,
        resp.explanation,
        resp.achieved_loss_pct * 100.0,
        resp.achieved_loss_reporting
            .map(|v| format!("{v:+.2} {}", resp.reporting_currency))
            .unwrap_or_else(|| "n/a".to_string()),
        resp.mahalanobis_distance,
        resp.plausibility_label,
        resp.remaining_liquid_assets
            .map(|v| format!("{v:.2} {}", resp.reporting_currency))
            .unwrap_or_else(|| "n/a".to_string()),
    );
    Ok((md, serde_json::to_value(&resp).map_err(|e| e.to_string())?))
}

async fn tool_manage_optimizations(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "");
    let action = action.as_str();
    match action {
        "list" => {
            let mut list = state
                .store
                .list_optimizations()
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            for rec in &mut list {
                nami_math::revalidate_saved_optimization(&mut rec.response);
            }
            Ok((
                format!("Found {} saved optimization run(s).", list.len()),
                json!({ "optimizations": list }),
            ))
        }
        "get" => {
            let id = args
                .get("optimization_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'optimization_id'.".to_string())?;
            let mut rec = state
                .store
                .get_optimization(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?
                .ok_or_else(|| format!("Saved optimization '{id}' not found."))?;
            nami_math::revalidate_saved_optimization(&mut rec.response);
            Ok((
                format!("### Saved Optimization: **{}** (`{}`)", rec.name, rec.id),
                json!({ "optimization": rec }),
            ))
        }
        "save" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'name'.".to_string())?;
            let resp_val = args
                .get("response")
                .cloned()
                .ok_or_else(|| "Missing 'response' object.".to_string())?;
            let mut response: PortfolioOptimizeResponse =
                serde_json::from_value(resp_val).map_err(|e| format!("Invalid response: {e}"))?;
            nami_math::revalidate_saved_optimization(&mut response);
            if !response.trade_ready.unwrap_or(response.feasible)
                || response.is_relaxed_illustration.unwrap_or(false)
            {
                return Err(format!(
                    "Cannot save '{}' because the optimization is not trade-ready ({}).",
                    name.trim(),
                    response
                        .conflicting_constraints
                        .first()
                        .cloned()
                        .unwrap_or_else(|| response.solver_status.clone())
                ));
            }
            let parsed_tags: Vec<String> = match args.get("tags") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => {
                    serde_json::from_value(v.clone()).map_err(|e| format!("Invalid 'tags': {e}"))?
                }
            };
            let mut rec = SavedOptimizationRecord {
                id: String::new(),
                name: name.trim().to_string(),
                notes: args
                    .get("notes")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                tags: parsed_tags,
                selector_label: response.portfolio_name.clone(),
                portfolio_id: args
                    .get("portfolio_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                group_id: args
                    .get("group_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reporting_currency: response
                    .reporting_currency
                    .clone()
                    .unwrap_or_else(|| "USD".to_string()),
                target_weights: response.optimized.holdings.clone(),
                executable_plan: response.executable_plan.clone(),
                response,
                created_at: Utc::now(),
            };
            let id = state
                .store
                .save_optimization(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = id.clone();
            state
                .audit("optimization.save", "optimization", Some(id), Some(ctx))
                .await;
            Ok((
                format!("Saved optimization **{}** (`{}`).", rec.name, rec.id),
                json!({ "optimization": rec }),
            ))
        }
        "delete" => {
            let id = args
                .get("optimization_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'optimization_id'.".to_string())?;
            state
                .store
                .delete_optimization(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Deleted saved optimization `{id}`."),
                json!({ "deleted": id }),
            ))
        }
        "drift" => {
            let id = args
                .get("optimization_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'optimization_id'.".to_string())?;
            let mode: ShareRoundingMode = match args.get("share_rounding_mode") {
                None | Some(Value::Null) => ShareRoundingMode::default(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'share_rounding_mode': {e}"))?,
            };
            let drift = wealth_service::compute_saved_optimization_drift(state, id, mode)
                .await
                .map_err(api_err_str)?;
            let mut md = format!(
                "### Allocation Drift — {} (`{}`)\nMax drift: {:.2}% · One-way rebalance turnover: {:.2}%\n",
                drift.optimization_name,
                drift.optimization_id,
                drift.max_abs_drift * 100.0,
                drift.one_way_rebalance_turnover * 100.0
            );
            for r in drift.rows.iter().take(10) {
                let sh = r
                    .rebalance_shares
                    .map(|s| format!(" ({s:+.2} sh)"))
                    .unwrap_or_default();
                let _ = writeln!(
                    md,
                    "- `{}`: current {:.1}% vs target {:.1}% -> **{}**{sh}",
                    r.ticker,
                    r.current_weight * 100.0,
                    r.target_weight * 100.0,
                    r.action
                );
            }
            Ok((md, serde_json::to_value(&drift).map_err(|e| e.to_string())?))
        }
        "save_target" => {
            let id = args
                .get("optimization_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'optimization_id'.".to_string())?;
            let mut opt = state
                .store
                .get_optimization(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?
                .ok_or_else(|| format!("Saved optimization '{id}' not found."))?;
            nami_math::revalidate_saved_optimization(&mut opt.response);
            if !opt.response.trade_ready.unwrap_or(opt.response.feasible)
                || opt.response.is_relaxed_illustration.unwrap_or(false)
            {
                return Err(format!(
                    "Optimization '{}' is not trade-ready ({}) and cannot be saved as a target portfolio.",
                    opt.name,
                    opt.response
                        .conflicting_constraints
                        .first()
                        .cloned()
                        .unwrap_or_else(|| opt.response.solver_status.clone())
                ));
            }
            let now = Utc::now();
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{} — Target", opt.name));
            let mut rec = SavedPortfolioRecord {
                id: String::new(),
                name,
                description: format!("Target allocation saved from optimization '{}'.", opt.name),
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
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = pid.clone();
            Ok((
                format!("Saved target proposal as separate portfolio **{}** (`{}`). Actual holdings unchanged.", rec.name, rec.id),
                json!({ "portfolio": rec }),
            ))
        }
        other => Err(format!(
            "Unsupported manage_optimizations action '{other}'."
        )),
    }
}

async fn tool_simulate_what_if(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "simulate");
    let action = action.as_str();
    match action {
        "simulate" => {
            let sel = parse_selector_from_args(args)?;
            let acts: Vec<WhatIfAction> = args
                .get("actions")
                .cloned()
                .ok_or_else(|| "Missing 'actions' array.".to_string())
                .and_then(|v| {
                    serde_json::from_value(v).map_err(|e| format!("Invalid actions: {e}"))
                })?;
            let resp = wealth_service::simulate_what_if_actions(state, &sel, &acts)
                .await
                .map_err(api_err_str)?;
            let md = format!(
                "### What-If Simulation — {} ({})\n- **NAV:** {:.2} -> {:.2} ({:+.2} {})\n- **Cash:** {:.2} -> {:.2} ({:+.2})\n- **Vol:** {} -> {}\n- **Worst Stress:** {} -> {}{}\n\nActual holdings were not modified. _{DISCLAIMER_SHORT}_",
                resp.scope_label,
                resp.reporting_currency,
                resp.before.nav,
                resp.after.nav,
                resp.nav_delta,
                resp.reporting_currency,
                resp.before.cash_balance,
                resp.after.cash_balance,
                resp.cash_delta,
                resp.risk_before_vol
                    .map(|v| format!("{:.2}%", v * 100.0))
                    .unwrap_or_else(|| "n/a".to_string()),
                resp.risk_after_vol
                    .map(|v| format!("{:.2}%", v * 100.0))
                    .unwrap_or_else(|| "n/a".to_string()),
                resp.worst_stress_before
                    .map(|v| format!("{:+.2}%", v * 100.0))
                    .unwrap_or_else(|| "n/a".to_string()),
                resp.worst_stress_after
                    .map(|v| format!("{:+.2}%", v * 100.0))
                    .unwrap_or_else(|| "n/a".to_string()),
                resp.notes
                    .iter()
                    .map(|n| format!("\n- **Note:** {n}"))
                    .collect::<String>(),
            );
            Ok((md, serde_json::to_value(&resp).map_err(|e| e.to_string())?))
        }
        "list" => {
            let list = state
                .store
                .list_what_ifs()
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Found {} saved What-If scenario(s).", list.len()),
                json!({ "what_ifs": list }),
            ))
        }
        "get" => {
            let id = args
                .get("what_if_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'what_if_id'.".to_string())?;
            let rec = state
                .store
                .get_what_if(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?
                .ok_or_else(|| format!("What-If scenario '{id}' not found."))?;
            Ok((
                format!("### What-If Scenario: **{}** (`{}`)", rec.name, rec.id),
                json!({ "what_if": rec }),
            ))
        }
        "save" => {
            let sel = parse_selector_from_args(args)?;
            let acts: Vec<WhatIfAction> = args
                .get("actions")
                .cloned()
                .ok_or_else(|| "Missing 'actions' array.".to_string())
                .and_then(|v| {
                    serde_json::from_value(v).map_err(|e| format!("Invalid actions: {e}"))
                })?;
            let now = Utc::now();
            let mut rec = WhatIfScenarioRecord {
                id: String::new(),
                name: args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Saved What-If")
                    .to_string(),
                notes: args
                    .get("notes")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                tags: match args.get("tags") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(v) => serde_json::from_value(v.clone())
                        .map_err(|e| format!("Invalid 'tags': {e}"))?,
                },
                base_selector: sel,
                actions: acts,
                created_at: now,
                updated_at: now,
            };
            let id = state
                .store
                .save_what_if(&rec)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            rec.id = id.clone();
            state
                .audit("what_if.save", "what_if", Some(id), Some(ctx))
                .await;
            Ok((
                format!("Saved What-If scenario **{}** (`{}`).", rec.name, rec.id),
                json!({ "what_if": rec }),
            ))
        }
        "delete" => {
            let id = args
                .get("what_if_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'what_if_id'.".to_string())?;
            state
                .store
                .delete_what_if(id)
                .await
                .map_err(|e| api_err_str(map_store_error(e)))?;
            Ok((
                format!("Deleted What-If scenario `{id}`."),
                json!({ "deleted": id }),
            ))
        }
        other => Err(format!("Unsupported simulate_what_if action '{other}'.")),
    }
}

async fn tool_reconcile_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let action = requested_action(args, "reconcile");
    let action = action.as_str();
    match action {
        "migration_preview" => {
            let report = wealth_service::preview_household_migration(state)
                .await
                .map_err(api_err_str)?;
            let md = format!(
                "### Household Migration Preview (DRY-RUN — Zero Changes Applied)\n- Source portfolios: {} · Snapshots: {} · Duplicates detected: {} · Unique balances preserved: {} · Legacy FX-cash proposals: {} · Already clean: {}\n",
                report.source_portfolio_ids.len(),
                report.snapshot_portfolio_ids.len(),
                report.duplicate_positions_detected,
                report.unique_snapshot_positions_preserved,
                report.legacy_fx_cash_proposals.len(),
                report.already_clean
            );
            return Ok((
                md,
                serde_json::to_value(&report).map_err(|e| e.to_string())?,
            ));
        }
        "migration_apply" => {
            let report = wealth_service::apply_household_migration(state, Some(ctx))
                .await
                .map_err(api_err_str)?;
            let md = format!(
                "### Household Migration Applied\n- Backup ID: `{}` · Changes applied: {} · Already clean: {}\n",
                report.backup_id.as_deref().unwrap_or("none"),
                report.changes.len(),
                report.already_clean
            );
            return Ok((
                md,
                serde_json::to_value(&report).map_err(|e| e.to_string())?,
            ));
        }
        "migration_revert" => {
            let backup_id = args
                .get("backup_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'backup_id' for migration_revert.".to_string())?;
            let res = wealth_service::revert_household_migration(state, backup_id, Some(ctx))
                .await
                .map_err(api_err_str)?;
            return Ok((
                format!(
                    "### Household Migration Reverted\n- Restored backup `{backup_id}` ({} portfolios restored).\n",
                    res["restored_portfolios"].as_u64().unwrap_or(0)
                ),
                res,
            ));
        }
        "reconcile" => {}
        other => {
            return Err(format!(
                "Unsupported reconcile_portfolio_data action '{other}'. Expected reconcile, migration_preview, migration_apply, or migration_revert."
            ));
        }
    }
    let mut cleaned = args.clone();
    cleaned.remove("action");
    cleaned.remove("backup_id");
    let input: ReconcileRequestInput = serde_json::from_value(Value::Object(cleaned))
        .map_err(|e| format!("Invalid reconcile parameters: {e}"))?;
    let report = wealth_service::run_portfolio_reconciliation(state, &input, Some(ctx))
        .await
        .map_err(api_err_str)?;
    let mode_label = if report.dry_run {
        "DRY-RUN PREVIEW (no holdings modified)"
    } else {
        "APPLIED"
    };
    let mut md = format!(
        "### Portfolio Reconciliation — {} [{mode_label}]\n- Added: {} · Changed: {} · Removed: {} · Unchanged: {} · Duplicates skipped: {} · Ambiguous skipped: {}\n",
        report.portfolio_name,
        report.added_count,
        report.changed_count,
        report.removed_count,
        report.unchanged_count,
        report.duplicate_skipped_count,
        report.ambiguous_skipped_count
    );
    for warning in &report.warnings {
        md.push_str(&format!("- ⚠️ {warning}\n"));
    }
    Ok((
        md,
        serde_json::to_value(&report).map_err(|e| e.to_string())?,
    ))
}

async fn tool_generate_report(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<(String, Value), String> {
    let sel = parse_selector_from_args(args)?;
    let include_risk = args
        .get("include_risk")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_stress = args
        .get("include_stress")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let report =
        wealth_service::generate_household_report(state, &sel, include_risk, include_stress)
            .await
            .map_err(api_err_str)?;
    let summary = report["summary"]
        .as_str()
        .unwrap_or("Portfolio investment report generated.")
        .to_string();
    Ok((
        format!("### Household Investment Report\n{summary}\n\n_{DISCLAIMER_SHORT}_"),
        report,
    ))
}

/// Additional static MCP resources for groups, tags, instruments, optimizations, and balance sheet.
pub fn wealth_static_resources() -> Vec<Value> {
    vec![
        json!({
            "uri": "nami://groups",
            "name": "Portfolio Groups",
            "title": "Saved Static & Dynamic Portfolio Groups",
            "description": "All persistent static nested groups and dynamic tag-rule portfolio groups.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://tags",
            "name": "Tags & Classification Rules",
            "title": "Structured Tag Catalog & Auto-Classification Rules",
            "description": "Tag definitions, categories, and automatic classification rules.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://instruments",
            "name": "Instrument Registry & Risk Proxies",
            "title": "Multi-Asset Instrument Registry & Analytical Risk Proxies",
            "description": "Built-in verified mutual funds, crypto, multicurrency cash, and custom risk proxies.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://optimizations",
            "name": "Saved Optimizations",
            "title": "Saved Optimization Runs & Target Allocations",
            "description": "Persisted portfolio optimization proposals and target weight schedules.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://household/balance-sheet",
            "name": "Household Balance Sheet",
            "title": "Live Consolidated Household MTM Balance Sheet",
            "description": "Real-time multicurrency household balance sheet across active saved portfolios.",
            "mimeType": "application/json",
        }),
    ]
}

pub async fn read_wealth_resource(
    state: &AppState,
    uri: &str,
) -> Option<Result<Value, (i64, String)>> {
    let payload_res: Result<Value, String> = match uri {
        "nami://groups" => state
            .store
            .list_groups()
            .await
            .map(|g| json!({ "groups": g }))
            .map_err(|e| api_err_str(map_store_error(e))),
        "nami://tags" => {
            let tags = state
                .store
                .list_tags()
                .await
                .map_err(|e| api_err_str(map_store_error(e)));
            let rules = state
                .store
                .list_tag_rules()
                .await
                .map_err(|e| api_err_str(map_store_error(e)));
            match (tags, rules) {
                (Ok(t), Ok(r)) => Ok(json!({ "tags": t, "rules": r })),
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        "nami://instruments" => wealth_service::list_merged_instruments(state)
            .await
            .map(|list| json!({ "instruments": list }))
            .map_err(api_err_str),
        "nami://optimizations" => state
            .store
            .list_optimizations()
            .await
            .map(|list| json!({ "optimizations": list }))
            .map_err(|e| api_err_str(map_store_error(e))),
        "nami://household/balance-sheet" => {
            let sel = UnifiedPortfolioSelector {
                include_proxies: true,
                ..Default::default()
            };
            wealth_service::generate_household_report(state, &sel, false, false)
                .await
                .map_err(api_err_str)
        }
        _ if uri.starts_with("nami://groups/") => {
            let gid = uri.trim_start_matches("nami://groups/");
            match state.store.get_group(gid).await {
                Ok(Some(g)) => {
                    let snaps = state
                        .store
                        .list_group_snapshots(gid)
                        .await
                        .unwrap_or_default();
                    Ok(json!({ "group": g, "snapshots": snaps }))
                }
                Ok(None) => {
                    return Some(Err((-32002, format!("Group resource '{uri}' not found."))))
                }
                Err(e) => Err(api_err_str(map_store_error(e))),
            }
        }
        _ => return None,
    };

    Some(match payload_res {
        Ok(val) => match serde_json::to_string_pretty(&val) {
            Ok(text) => Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text,
                }]
            })),
            Err(e) => Err((-32603, e.to_string())),
        },
        Err(msg) => Err((-32603, msg)),
    })
}

/// 4 new household & wealth-management workflow prompts.
pub fn wealth_prompt_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "household_daily_review",
            "title": "Household Daily MTM & P&L Review",
            "description": "Review consolidated household MTM NAV, daily local vs FX P&L drivers, immediate cash liquidity, and top movers.",
            "arguments": [
                { "name": "currency", "description": "Reporting currency (e.g. JPY, USD, SGD).", "required": false },
                { "name": "group_id", "description": "Optional portfolio group ID.", "required": false }
            ]
        }),
        json!({
            "name": "rebalance_and_tax_aware_optimize",
            "title": "Tax-Aware Executable-Share Optimization",
            "description": "Optimize a household group while preserving NISA/Retirement wrappers, limiting thematic concentration, and outputting exact shares to buy/sell.",
            "arguments": [
                { "name": "group_id", "description": "Portfolio group ID to optimize.", "required": false },
                { "name": "currency", "description": "Reporting currency.", "required": false }
            ]
        }),
        json!({
            "name": "reconcile_external_holdings",
            "title": "Reconcile External Brokerage / Aggregator Data",
            "description": "Preview and verify holding differences from brokerage or authorized connector data before updating persistent portfolios.",
            "arguments": [
                { "name": "portfolio_id", "description": "Target saved portfolio ID.", "required": false }
            ]
        }),
        json!({
            "name": "monthly_investment_report",
            "title": "Generate Monthly Household Investment Report",
            "description": "Build a structured monthly report covering MTM net worth, TWR/XIRR performance, concentration, risk-vs-capital, FX impact, and stress resilience.",
            "arguments": [
                { "name": "currency", "description": "Reporting currency (default JPY or USD).", "required": false }
            ]
        }),
    ]
}

pub fn get_wealth_prompt(name: &str, args: &Map<String, Value>) -> Option<Value> {
    let ccy = args
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("JPY");
    match name {
        "household_daily_review" => Some(json!({
            "description": "Daily household MTM, FX attribution, and liquidity review.",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "1. Call `manage_portfolio_groups` (action='list') and `list_portfolios` to locate the household scope.\n\
                         2. Call `get_mtm_valuation` in reporting_currency='{ccy}' to obtain NAV, daily local vs FX P&L, liquidity tiers, and coverage.\n\
                         3. Summarize top gainers/losers, FX contribution, immediate available cash, and any stale/unpriced positions."
                    )
                }
            }]
        })),
        "rebalance_and_tax_aware_optimize" => Some(json!({
            "description": "Tax-aware household optimization with exact executable share quantities.",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "1. Call `get_mtm_valuation` (reporting_currency='{ccy}') and `get_risk_analytics` to inspect current weights vs risk contributions.\n\
                         2. Call `optimize_portfolio` with `reporting_currency='{ccy}'`, `share_rounding_mode='exchange_lot'` (or `'integer'`), and `household_constraints` preserving NISA/Retirement wrappers.\n\
                         3. Present exact shares to buy/sell per ticker (`current_shares` -> `target_shares_rounded` -> `delta_shares`), residual cash, post-rounding risk/stress improvements, and offer to save via `manage_optimizations`."
                    )
                }
            }]
        })),
        "reconcile_external_holdings" => Some(json!({
            "description": "Safe dry-run reconciliation of external holdings.",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": "1. Call `list_portfolios` to identify the target portfolio_id.\n2. Call `reconcile_portfolio_data` with `dry_run: true` and the structured candidate holdings.\n3. Present all added, changed, removed, and duplicate-skipped entries clearly and ask for confirmation before calling with `dry_run: false`."
                }
            }]
        })),
        "monthly_investment_report" => Some(json!({
            "description": "Full monthly household investment report.",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "Call `generate_portfolio_report` with reporting_currency='{ccy}', include_risk=true, include_stress=true, and present a structured monthly report covering net worth, liquidity, performance (honestly citing data_basis), concentration, risk-vs-capital, FX exposure, and stress resilience."
                    )
                }
            }]
        })),
        _ => None,
    }
}
