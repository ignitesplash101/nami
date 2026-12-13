//! Authenticated Streamable HTTP MCP tools (20 tools), resources (4 static), and workflow
//! prompt (1 prompt) for Admin-Only Nami Wealth Personal Financial Planning.
//!
//! Security & parity invariants:
//! - Hidden from `tools/list`, `resources/list`, and `prompts/list` AND rejected on direct
//!   `tools/call` / `resources/read` / `prompts/get` whenever `PERSONAL_WEALTH_ENABLED=false`.
//! - Dual-check least privilege: EVERY operation checks BOTH authorization to read the
//!   underlying household data (`portfolio:read`) AND permission for the requested action
//!   (`portfolio:write`, `portfolio:admin`, `analytics:run`, `optimize:run`, `reports:read`).
//!   A read-only token is NEVER promoted to write, run, export, or delete.
//! - 100% delegates to `crate::personal_wealth_service` so UI, HTTP, and MCP produce
//!   identical numbers, manifests, and audit trails.

use chrono::NaiveDate;
use serde_json::{json, Map, Value};

use nami_core::personal_wealth::{
    EntityViewMode, GoalAllocationRequest, HouseholdStressSpec, MonteCarloConfig,
};
use nami_core::security::{
    SCOPE_ANALYTICS_RUN, SCOPE_OPTIMIZE_RUN, SCOPE_PORTFOLIO_ADMIN, SCOPE_PORTFOLIO_READ,
    SCOPE_PORTFOLIO_WRITE, SCOPE_REPORTS_READ,
};

use crate::context::RequestContext;
use crate::errors::ApiError;
use crate::oauth::McpCaller;
use crate::personal_wealth_service::{
    self, CreateSnapshotInput, ImportApplyInput, ImportPreviewInput, ProjectWealthInput,
    RecordCashflowInput, UpdateHouseholdInput, UpsertAccountInput, UpsertCashflowRuleInput,
    UpsertCommitmentInput, UpsertGoalInput, UpsertPlanInput, UpsertReserveInput,
    WealthQueryOptions, DEFAULT_PW_OWNER_ID,
};
use crate::state::AppState;

/// Exact 20 MCP tool names owned by Nami Wealth Personal Planning.
pub const PERSONAL_WEALTH_TOOL_NAMES: &[&str] = &[
    "get_net_worth",
    "get_balance_sheet",
    "get_wealth_history",
    "manage_wealth_accounts",
    "manage_wealth_snapshots",
    "reconcile_wealth",
    "import_wealth_snapshot",
    "manage_cashflows",
    "analyze_cashflow",
    "get_liquidity_runway",
    "create_financial_goal",
    "manage_financial_goals",
    "manage_wealth_plans",
    "project_wealth",
    "simulate_wealth_paths",
    "stress_household",
    "optimize_goal_allocation",
    "get_wealth_insights",
    "manage_wealth_runs",
    "export_wealth_report",
];

pub const PERSONAL_WEALTH_LONG_TOOLS: &[&str] =
    &["simulate_wealth_paths", "optimize_goal_allocation"];

pub fn is_personal_wealth_tool(name: &str) -> bool {
    PERSONAL_WEALTH_TOOL_NAMES.contains(&name)
}

/// Return ALL OAuth scopes required simultaneously for `(tool_name, args)` so every tool
/// requires both authorization to read the underlying data AND permission for the action.
pub fn required_scopes_for_personal_wealth_tool(
    tool_name: &str,
    args: &Map<String, Value>,
) -> Vec<&'static str> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    match tool_name {
        "get_net_worth"
        | "get_balance_sheet"
        | "get_wealth_history"
        | "analyze_cashflow"
        | "get_liquidity_runway"
        | "get_wealth_insights" => vec![SCOPE_PORTFOLIO_READ],

        "create_financial_goal" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],

        "manage_wealth_accounts"
        | "manage_wealth_snapshots"
        | "manage_cashflows"
        | "manage_financial_goals"
        | "manage_wealth_plans" => match action.as_str() {
            "list" | "get" | "inspect" | "evaluate" | "compare" | "review_queue"
            | "get_household" => {
                vec![SCOPE_PORTFOLIO_READ]
            }
            "delete" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_ADMIN],
            _ => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
        },

        "reconcile_wealth" => match action.as_str() {
            "" | "inspect" | "conflicts" | "preview" => vec![SCOPE_PORTFOLIO_READ],
            "revert" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
            _ => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
        },

        "import_wealth_snapshot" => {
            let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
            let allow_removals = args
                .get("allow_removals")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match action.as_str() {
                "apply" => {
                    if allow_removals {
                        vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_ADMIN]
                    } else {
                        vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE]
                    }
                }
                "revert" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
                "preview" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
                _ if !dry_run => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
                _ => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
            }
        }

        "project_wealth" | "simulate_wealth_paths" | "stress_household" => {
            let save_run = args
                .get("save_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if save_run {
                vec![
                    SCOPE_PORTFOLIO_READ,
                    SCOPE_ANALYTICS_RUN,
                    SCOPE_PORTFOLIO_WRITE,
                ]
            } else {
                vec![SCOPE_PORTFOLIO_READ, SCOPE_ANALYTICS_RUN]
            }
        }

        "optimize_goal_allocation" => {
            let save_run = args
                .get("save_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if save_run {
                vec![
                    SCOPE_PORTFOLIO_READ,
                    SCOPE_OPTIMIZE_RUN,
                    SCOPE_PORTFOLIO_WRITE,
                ]
            } else {
                vec![SCOPE_PORTFOLIO_READ, SCOPE_OPTIMIZE_RUN]
            }
        }

        "manage_wealth_runs" => match action.as_str() {
            "list" | "get" | "compare" | "job_status" => vec![SCOPE_PORTFOLIO_READ],
            "replay" => vec![SCOPE_PORTFOLIO_READ, SCOPE_ANALYTICS_RUN],
            "cancel_job" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
            "delete" => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_ADMIN],
            _ => vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE],
        },

        "export_wealth_report" => {
            let action_restore = action == "restore";
            if action_restore {
                vec![SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_ADMIN]
            } else {
                vec![SCOPE_PORTFOLIO_READ, SCOPE_REPORTS_READ]
            }
        }

        _ => vec![SCOPE_PORTFOLIO_ADMIN],
    }
}

/// Enforce dual-check least-privilege scopes on a Personal Wealth tool call.
pub fn check_personal_wealth_scope(
    caller: &McpCaller,
    tool_name: &str,
    args: &Map<String, Value>,
) -> Result<(), String> {
    let required = required_scopes_for_personal_wealth_tool(tool_name, args);
    let missing: Vec<&str> = required
        .into_iter()
        .filter(|s| !caller.has_scope(s))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Insufficient OAuth scope for tool '{tool_name}': missing [{}] (granted '{}').",
            missing.join(", "),
            caller.scope
        ))
    }
}

fn tool_annotations(title: &str, read_only: bool, destructive: bool, idempotent: bool) -> Value {
    json!({
        "title": title,
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": false,
    })
}

fn common_query_props() -> Value {
    json!({
        "household_id": { "type": "string", "description": "Authorized household ID (defaults to 'default')." },
        "reporting_currency": { "type": "string", "enum": ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] },
        "as_of_date": { "type": "string", "description": "YYYY-MM-DD point-in-time cutoff (never uses future observations)." },
        "entity_view": { "type": "string", "enum": ["household_only", "business_only", "combined"], "default": "household_only" },
        "plan_id": { "type": "string" }
    })
}

/// Exact 20 Personal Wealth tool definitions exposed ONLY when `PERSONAL_WEALTH_ENABLED=true`.
pub fn personal_wealth_tool_definitions(enabled: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    let qp = common_query_props();
    vec![
        json!({
            "name": "get_net_worth",
            "description": "Compute reconciled household gross assets, liabilities (positive owed), net worth, liquid assets, available cash after reserves & card set-asides, restricted wealth, and liquidity by currency ($0 AI).",
            "inputSchema": { "type": "object", "properties": qp },
            "annotations": tool_annotations("Get Household Net Worth", true, false, true),
        }),
        json!({
            "name": "get_balance_sheet",
            "description": "Return the full reconciled household balance sheet with inclusions, exclusions (aggregates/superseded/future/commitments), control-total checks, ambiguous matches, unknown counts, measure definitions, and RunManifest.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "entity_view": { "type": "string", "enum": ["household_only", "business_only", "combined"] },
                    "limit": { "type": "integer", "description": "Optional page size for paginated inclusions drill-down." },
                    "offset": { "type": "integer", "default": 0 }
                }
            },
            "annotations": tool_annotations("Get Reconciled Household Balance Sheet", true, false, true),
        }),
        json!({
            "name": "get_wealth_history",
            "description": "Return dated net-worth history across snapshots and a non-overlapping net-worth change waterfall (external flows, market moves, FX, debt change, coverage change, and visible residual).",
            "inputSchema": { "type": "object", "properties": qp },
            "annotations": tool_annotations("Get Net Worth History & Change Waterfall", true, false, true),
        }),
        json!({
            "name": "manage_wealth_accounts",
            "description": "Manage household configuration, portfolio/group links, and accounts/manual assets/debts/pensions/future commitments (list, get, get_household, update_household, upsert, archive, restore, delete with confirm=true).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "get", "get_household", "update_household", "upsert", "archive", "restore", "delete"] },
                    "household_id": { "type": "string" },
                    "account_id": { "type": "string" },
                    "include_archived": { "type": "boolean", "default": false },
                    "account": { "type": "object" },
                    "household": { "type": "object" },
                    "expected_revision": { "type": "integer" },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage Household & Wealth Accounts", false, false, false),
        }),
        json!({
            "name": "manage_wealth_snapshots",
            "description": "Manage dated balance snapshots (list, create, archive, restore, delete with confirm=true). Rejects silent look-ahead and separates aggregate control totals from itemized accounts.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "archive", "restore", "delete"] },
                    "household_id": { "type": "string" },
                    "snapshot_id": { "type": "string" },
                    "include_archived": { "type": "boolean", "default": false },
                    "snapshot": { "type": "object" },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage Wealth Balance Snapshots", false, false, false),
        }),
        json!({
            "name": "reconcile_wealth",
            "description": "Inspect cross-source balance sheet conflicts, control-total variances, ambiguous matches, unknown valuations, or revert an applied import audit record cleanly.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["inspect", "conflicts", "revert"], "default": "inspect" },
                    "household_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "audit_id": { "type": "string", "description": "Required when action='revert'." }
                }
            },
            "annotations": tool_annotations("Reconcile Household Wealth & Revert Imports", false, false, false),
        }),
        json!({
            "name": "import_wealth_snapshot",
            "description": "Preview-first multi-shape household import (CSV/TSV/paste/JSON/assistant_handoff) across dated account balances, latest named holdings, monthly category summaries, dated transactions, overseas brokerages, and business summaries. Apply requires explicit preview_id + confirm_apply=true and is atomic & idempotent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["preview", "apply", "revert"], "default": "preview" },
                    "household_id": { "type": "string" },
                    "dry_run": { "type": "boolean", "default": true },
                    "source_kind": { "type": "string", "enum": ["paste", "csv", "tsv", "structured_json", "manual", "assistant_handoff"] },
                    "data_shape": { "type": "string", "enum": ["dated_account_balances", "latest_named_holdings", "monthly_category_summary", "dated_transactions", "overseas_brokerage_statement", "business_summary"] },
                    "source_label": { "type": "string" },
                    "default_currency": { "type": "string" },
                    "balance_as_of_date": { "type": "string" },
                    "holdings_as_of_date": { "type": "string" },
                    "period_start": { "type": "string" },
                    "period_end": { "type": "string" },
                    "raw_text": { "type": "string" },
                    "structured_rows": { "type": "array", "items": { "type": "object" } },
                    "allow_removals_proposal": { "type": "boolean", "default": false },
                    "preview_id": { "type": "string" },
                    "confirm_apply": { "type": "boolean", "default": false },
                    "idempotency_key": { "type": "string" },
                    "expected_input_digest": { "type": "string" },
                    "allow_removals": { "type": "boolean", "default": false },
                    "confirm_removals": { "type": "boolean", "default": false },
                    "audit_id": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Preview & Apply Household Statement Import", false, false, false),
        }),
        json!({
            "name": "manage_cashflows",
            "description": "Manage classified cashflow entries, recurring commitments, protected reserve policies, and classification rules (list, record, upsert_commitment, upsert_reserve, upsert_rule, delete with confirm=true).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "record", "upsert_commitment", "upsert_reserve", "upsert_rule", "delete"] },
                    "household_id": { "type": "string" },
                    "id": { "type": "string" },
                    "entry": { "type": "object" },
                    "commitment": { "type": "object" },
                    "reserve": { "type": "object" },
                    "rule": { "type": "object" },
                    "expected_revision": { "type": "integer" },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage Cashflows, Commitments, Reserves & Rules", false, false, false),
        }),
        json!({
            "name": "analyze_cashflow",
            "description": "Analyze monthly cash flows across household_only, business_only, or combined views: actual vs normalized spending, card purchase vs settlement reconciliation, internal transfer elimination, loan interest vs principal, saving rate, and review queue.",
            "inputSchema": { "type": "object", "properties": qp },
            "annotations": tool_annotations("Analyze Household & Business Cash Flows", true, false, true),
        }),
        json!({
            "name": "get_liquidity_runway",
            "description": "Compute income-stop essential expense runway AND projected forward cash calendar reporting first deficit date, amount, and currency without fake zeros or infinities.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "horizon_months": { "type": "integer", "default": 24 }
                }
            },
            "annotations": tool_annotations("Get Liquidity Runway & Forward Cash Calendar", true, false, true),
        }),
        json!({
            "name": "create_financial_goal",
            "description": "Create a persisted financial goal (home_purchase, emergency_reserve, education, retirement, relocation, custom) with currency, deadline, priority, earmarks, FX restrictions, and optional mortgage/rate-reset schedule.",
            "inputSchema": {
                "type": "object",
                "required": ["name", "target_amount"],
                "properties": {
                    "household_id": { "type": "string" },
                    "goal_id": { "type": "string" },
                    "name": { "type": "string" },
                    "goal_kind": { "type": "string", "enum": ["home_purchase", "emergency_reserve", "education", "retirement", "relocation", "custom"] },
                    "target_amount": { "type": "number" },
                    "currency": { "type": "string" },
                    "deadline_date": { "type": "string" },
                    "priority": { "type": "integer", "default": 10 },
                    "inflation_indexed": { "type": "boolean", "default": false },
                    "eligible_account_ids": { "type": "array", "items": { "type": "string" } },
                    "reserved_account_ids": { "type": "array", "items": { "type": "string" } },
                    "reserved_amount_override": { "type": "number" },
                    "contribution_rule": { "type": "object" },
                    "allow_restricted_assets_after": { "type": "string" },
                    "funding_restrictions": { "type": "array", "items": { "type": "string" } },
                    "home_purchase_plan": { "type": "object" }
                }
            },
            "annotations": tool_annotations("Create Financial Goal", false, false, false),
        }),
        json!({
            "name": "manage_financial_goals",
            "description": "List, evaluate single-allocation funding across all goals, update, archive, restore, or permanently delete financial goals (confirm=true).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "evaluate", "update", "archive", "restore", "delete"] },
                    "household_id": { "type": "string" },
                    "goal_id": { "type": "string" },
                    "goal": { "type": "object" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "include_archived": { "type": "boolean", "default": false },
                    "expected_revision": { "type": "integer" },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage & Evaluate Financial Goals", false, false, false),
        }),
        json!({
            "name": "manage_wealth_plans",
            "description": "Manage named, versioned financial plans and compare two plans non-destructively (list, upsert, compare, delete with confirm=true).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "upsert", "compare", "delete"] },
                    "household_id": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "plan": { "type": "object" },
                    "baseline_plan_id": { "type": "string" },
                    "comparison_plan_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "horizon_months": { "type": "integer", "default": 120 },
                    "include_archived": { "type": "boolean", "default": false },
                    "expected_revision": { "type": "integer" },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage & Compare Wealth Plans", false, false, false),
        }),
        json!({
            "name": "project_wealth",
            "description": "Run deterministic monthly household projection (up to 600 months) with dated life/income/relocation/rate-reset events, nominal & real series, zero-return baseline, and first liquidity deficit detection ($0 AI).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "horizon_months": { "type": "integer", "default": 120 },
                    "assumptions_override": { "type": "object" },
                    "events_override": { "type": "array", "items": { "type": "object" } },
                    "save_run": { "type": "boolean", "default": false },
                    "label": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Run Deterministic Wealth Projection", false, false, true),
        }),
        json!({
            "name": "simulate_wealth_paths",
            "description": "Run seeded, reproducible long-horizon Monte Carlo simulation (bounded batches, matched paths for plan comparisons, zero AI/network calls, strictly separate from 1-week predictive VaR/ES). Matches deterministic plan at zero volatility.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "horizon_months": { "type": "integer", "default": 360 },
                    "num_paths": { "type": "integer", "default": 2000 },
                    "batch_size": { "type": "integer", "default": 500 },
                    "seed": { "type": "integer", "default": 42 },
                    "plan_id": { "type": "string" },
                    "comparison_plan_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "assumptions_override": { "type": "object" },
                    "save_run": { "type": "boolean", "default": false },
                    "label": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Simulate Long-Horizon Wealth Paths (Seeded MC)", false, false, true),
        }),
        json!({
            "name": "stress_household",
            "description": "Run integrated household stress combining market/ticker shocks, FX shocks, property shocks, mortgage rate resets, employment/housing support loss, business distribution drops, and accelerated FX payments on one timeline with exact component reconciliation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "name": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "equity_price_shock_pct": { "type": "number" },
                    "ticker_shocks_pct": { "type": "object" },
                    "fx_shocks_vs_reporting_pct": { "type": "object" },
                    "fx_pair_shocks_pct": { "type": "object" },
                    "property_shock_pct": { "type": "number" },
                    "mortgage_rate_shock_apr": { "type": "number" },
                    "employment_income_shock_pct": { "type": "number" },
                    "housing_support_loss_monthly": { "type": "number" },
                    "housing_support_loss_currency": { "type": "string" },
                    "business_distribution_shock_pct": { "type": "number" },
                    "accelerated_payment": { "type": "object" },
                    "horizon_months": { "type": "integer", "default": 24 },
                    "save_run": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Stress Test Household Balance Sheet & Cashflow", false, false, true),
        }),
        json!({
            "name": "optimize_goal_allocation",
            "description": "Propose a goal-aware allocation over investable surplus strictly after protected reserves, debt service, and dated goal earmarks. Reuses existing portfolio optimizer and blocks acceptance fail-closed whenever certification fails; never executes trades or overwrites holdings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "household_id": { "type": "string" },
                    "selector": { "type": "object" },
                    "reporting_currency": { "type": "string" },
                    "plan_id": { "type": "string" },
                    "objective": { "type": "string" },
                    "max_turnover": { "type": "number" },
                    "preserve_wrappers": { "type": "array", "items": { "type": "string" } },
                    "share_rounding": { "type": "string", "enum": ["integer", "exchange_lot", "fractional"] },
                    "estimated_transaction_cost_bps": { "type": "number" },
                    "save_run": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Propose Goal-Aware Allocation (No Execution)", false, false, true),
        }),
        json!({
            "name": "get_wealth_insights",
            "description": "Compute deterministic, zero-AI prioritized household insights (liquidity shortfalls, underfunded/constrained goals, missing valuations, stale assets, spending spikes, concentration, review queue) with exact numerical reasons and drill-down targets.",
            "inputSchema": { "type": "object", "properties": qp },
            "annotations": tool_annotations("Get Deterministic Wealth Insights", true, false, true),
        }),
        json!({
            "name": "manage_wealth_runs",
            "description": "List, inspect, replay by saved seed/manifest, check/cancel simulation job status, or delete saved planning runs (confirm=true).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "get", "replay", "job_status", "cancel_job", "delete"] },
                    "household_id": { "type": "string" },
                    "run_id": { "type": "string" },
                    "job_id": { "type": "string" },
                    "limit": { "type": "integer", "default": 25 },
                    "confirm": { "type": "boolean", "default": false }
                }
            },
            "annotations": tool_annotations("Manage Saved Wealth Runs & Jobs", false, false, false),
        }),
        json!({
            "name": "export_wealth_report",
            "description": "Export household wealth report as JSON, Markdown, formula-safe CSV, or full encrypted-store backup JSON (or restore a validated backup when action='restore').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["export", "restore"], "default": "export" },
                    "household_id": { "type": "string" },
                    "reporting_currency": { "type": "string" },
                    "as_of_date": { "type": "string" },
                    "entity_view": { "type": "string", "enum": ["household_only", "business_only", "combined"] },
                    "format": { "type": "string", "enum": ["json", "markdown", "csv", "backup"], "default": "json" },
                    "bundle": { "type": "object", "description": "Required when action='restore'." }
                }
            },
            "annotations": tool_annotations("Export or Restore Household Wealth Report", true, false, true),
        }),
    ]
}

pub fn personal_wealth_static_resources(enabled: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    vec![
        json!({
            "uri": "nami://wealth/overview",
            "name": "Household Wealth Overview",
            "title": "Nami Wealth Overview",
            "description": "Reconciled net worth, available cash after commitments, liquidity runway, goals, and prioritized insights.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://wealth/balance-sheet",
            "name": "Household Balance Sheet",
            "title": "Nami Wealth Balance Sheet",
            "description": "Complete deduplicated household balance sheet with inclusions, exclusions, and control-total checks.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://wealth/goals",
            "name": "Household Financial Goals",
            "title": "Nami Wealth Goals",
            "description": "Single-allocation currency-aware funding evaluation across all household goals.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://wealth/plans",
            "name": "Household Wealth Plans",
            "title": "Nami Wealth Plans",
            "description": "Named versioned household financial plans and assumptions.",
            "mimeType": "application/json",
        }),
    ]
}

pub fn is_personal_wealth_resource(uri: &str) -> bool {
    uri.starts_with("nami://wealth/")
}

pub async fn read_personal_wealth_resource(
    state: &AppState,
    caller: &McpCaller,
    uri: &str,
) -> Option<Result<Value, (i64, String)>> {
    if !is_personal_wealth_resource(uri) {
        return None;
    }
    if !state.config.personal_wealth_enabled {
        return Some(Err((
            -32002,
            "Personal Wealth Planning is disabled (PERSONAL_WEALTH_ENABLED=false).".to_string(),
        )));
    }
    if !caller.has_scope(SCOPE_PORTFOLIO_READ) {
        return Some(Err((
            -32001,
            format!("Insufficient OAuth scope to read '{uri}': requires '{SCOPE_PORTFOLIO_READ}'."),
        )));
    }
    let scope = match personal_wealth_service::resolve_principal_scope(
        state,
        DEFAULT_PW_OWNER_ID,
        None,
        false,
    )
    .await
    {
        Ok(s) => s,
        Err(err) => return Some(Err((-32001, api_err_text(err)))),
    };
    let opts = WealthQueryOptions::default();
    let payload_res = match uri {
        "nami://wealth/overview" => personal_wealth_service::compute_overview(state, &scope, &opts)
            .await
            .and_then(|v| serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))),
        "nami://wealth/balance-sheet" => {
            personal_wealth_service::compute_balance_sheet(state, &scope, &opts)
                .await
                .and_then(|v| {
                    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
                })
        }
        "nami://wealth/goals" => {
            personal_wealth_service::evaluate_household_goals(state, &scope, &opts)
                .await
                .and_then(|v| {
                    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
                })
        }
        "nami://wealth/plans" => personal_wealth_service::list_plans(state, &scope, false)
            .await
            .and_then(|v| serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))),
        _ => {
            return Some(Err((
                -32002,
                format!("Unknown personal wealth resource: {uri}"),
            )));
        }
    };
    match payload_res {
        Ok(val) => {
            let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
            Some(Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text,
                }]
            })))
        }
        Err(err) => Some(Err((-32603, api_err_text(err)))),
    }
}

pub fn personal_wealth_prompt_definitions(enabled: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    vec![json!({
        "name": "household_wealth_review",
        "title": "Household Financial Planning Review",
        "description": "Zero-AI guided workflow answering net worth, available cash after commitments, goal funding by currency, and what breaks first under combined market/FX/income stress.",
        "arguments": [
            {
                "name": "reporting_currency",
                "description": "Preferred reporting currency (e.g. JPY, USD, SGD, HKD).",
                "required": false
            }
        ]
    })]
}

pub fn get_personal_wealth_prompt(
    enabled: bool,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Value> {
    if !enabled || name != "household_wealth_review" {
        return None;
    }
    let ccy = args
        .get("reporting_currency")
        .and_then(Value::as_str)
        .unwrap_or("JPY");
    Some(json!({
        "description": "Complete zero-AI household financial planning review.",
        "messages": [{
            "role": "user",
            "content": {
                "type": "text",
                "text": format!(
                    "1. Call `get_balance_sheet` and `get_wealth_history` in {ccy} to verify reconciled net worth, inclusions/exclusions, and net-worth change drivers.\n\
                     2. Call `get_liquidity_runway` and `analyze_cashflow` to confirm available cash after protected reserves and card obligations.\n\
                     3. Call `manage_financial_goals` (action='evaluate') and `get_wealth_insights` to surface the top goal or liquidity issue.\n\
                     4. Call `project_wealth` and `stress_household` to explain what breaks first if markets fall, FX shifts, or income/housing support changes."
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

fn api_err_text(err: ApiError) -> String {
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
    format!("[{code} / HTTP {}] {detail}", err.status.as_u16())
}

fn parse_query_options(args: &Map<String, Value>) -> Result<WealthQueryOptions, String> {
    let reporting_currency = args
        .get("reporting_currency")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let as_of_date = match args.get("as_of_date").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Some(
            NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
                .map_err(|e| format!("Invalid as_of_date '{s}': {e}"))?,
        ),
        _ => None,
    };
    let entity_view = match args.get("entity_view").and_then(Value::as_str) {
        Some("business_only") => EntityViewMode::BusinessOnly,
        Some("combined") => EntityViewMode::Combined,
        _ => EntityViewMode::HouseholdOnly,
    };
    let plan_id = args
        .get("plan_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let horizon_months = args
        .get("horizon_months")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    Ok(WealthQueryOptions {
        reporting_currency,
        as_of_date,
        entity_view,
        plan_id,
        horizon_months,
    })
}

/// Dispatch any of the 20 Personal Wealth MCP tools through `personal_wealth_service`.
pub async fn dispatch_personal_wealth_tool(
    state: &AppState,
    caller: &McpCaller,
    name: &str,
    args: &Map<String, Value>,
    ctx: Option<&RequestContext>,
) -> Value {
    if let Err(err) = personal_wealth_service::require_feature_enabled(state) {
        return tool_err(api_err_text(err));
    }
    if let Err(scope_err) = check_personal_wealth_scope(caller, name, args) {
        return tool_err(scope_err);
    }

    let req_hh = args.get("household_id").and_then(Value::as_str);
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let allow_create_hh = (name == "manage_wealth_accounts" && action == "update_household")
        || (name == "export_wealth_report" && action == "restore");

    let scope = match personal_wealth_service::resolve_principal_scope(
        state,
        DEFAULT_PW_OWNER_ID,
        req_hh,
        allow_create_hh,
    )
    .await
    {
        Ok(s) => s,
        Err(err) => return tool_err(api_err_text(err)),
    };

    let opts = match parse_query_options(args) {
        Ok(o) => o,
        Err(e) => return tool_err(e),
    };

    match name {
        "get_net_worth" => match personal_wealth_service::compute_net_worth_summary(state, &scope, &opts).await {
            Ok(val) => tool_ok(
                format!(
                    "Net worth: {:.2} {} (Assets {:.2}, Liabilities {:.2}, Free cash base {:.2} / all spot {:.2}).",
                    val["net_worth"].as_f64().unwrap_or(0.0),
                    val["reporting_currency"].as_str().unwrap_or("JPY"),
                    val["gross_assets"].as_f64().unwrap_or(0.0),
                    val["liabilities"].as_f64().unwrap_or(0.0),
                    val["available_cash_after_commitments_base_ccy_only"].as_f64().unwrap_or(0.0),
                    val["available_cash_after_commitments_all_ccy_spot"].as_f64().unwrap_or(0.0),
                ),
                val,
            ),
            Err(e) => tool_err(api_err_text(e)),
        },

        "get_balance_sheet" => match personal_wealth_service::compute_balance_sheet(state, &scope, &opts).await {
            Ok(mut bs) => {
                let total_inclusions = bs.inclusions.len();
                if let Some(limit) = args.get("limit").and_then(Value::as_u64).map(|v| v as usize) {
                    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                    bs.inclusions = bs
                        .inclusions
                        .into_iter()
                        .skip(offset)
                        .take(limit.clamp(1, 500))
                        .collect();
                }
                let summary = format!(
                    "Balance sheet ({} as of {}): Gross {:.2}, Liabilities {:.2}, Net worth {:.2} {} ({total_inclusions} included, {} excluded, {} unknown).",
                    bs.scope_label,
                    bs.manifest.as_of_date,
                    bs.gross_assets,
                    bs.liabilities,
                    bs.net_worth,
                    bs.reporting_currency,
                    bs.exclusions.len(),
                    bs.unknown_value_count
                );
                tool_ok(summary, serde_json::to_value(bs).unwrap_or(Value::Null))
            }
            Err(e) => tool_err(api_err_text(e)),
        },

        "get_wealth_history" => match personal_wealth_service::compute_wealth_history(state, &scope, &opts).await {
            Ok(hist) => tool_ok(
                format!(
                    "Wealth history: {} dated point(s) in {}.",
                    hist.points.len(),
                    hist.manifest.reporting_currency
                ),
                serde_json::to_value(hist).unwrap_or(Value::Null),
            ),
            Err(e) => tool_err(api_err_text(e)),
        },

        "manage_wealth_accounts" => match action.as_str() {
            "list" => {
                let inc_arch = args.get("include_archived").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::list_accounts(state, &scope, inc_arch).await {
                    Ok(list) => tool_ok(
                        format!("{} wealth account(s).", list.len()),
                        json!({ "accounts": list }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "get" => {
                let id = args.get("account_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::get_account(state, &scope, id).await {
                    Ok(rec) => tool_ok(
                        format!("Account '{}' ({}).", rec.name, rec.account_id),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "get_household" => match personal_wealth_service::load_household_config(state, &scope).await {
                Ok(cfg) => tool_ok(
                    format!("Household '{}' (rev {}).", cfg.name, cfg.revision),
                    serde_json::to_value(cfg).unwrap_or(Value::Null),
                ),
                Err(e) => tool_err(api_err_text(e)),
            },
            "update_household" => {
                let payload = args.get("household").cloned().unwrap_or_else(|| json!({}));
                let input: UpdateHouseholdInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid household payload: {e}")),
                };
                match personal_wealth_service::update_household_config(state, &scope, &input, ctx).await {
                    Ok(cfg) => tool_ok(
                        format!("Updated household '{}' (rev {}).", cfg.name, cfg.revision),
                        serde_json::to_value(cfg).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "upsert" => {
                let payload = args.get("account").cloned().unwrap_or_else(|| json!({}));
                let input: UpsertAccountInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid account payload: {e}")),
                };
                match personal_wealth_service::upsert_account(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Saved account '{}' ({}, rev {}).", rec.name, rec.account_id, rec.revision),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "archive" | "restore" => {
                let id = args.get("account_id").and_then(Value::as_str).unwrap_or("");
                let exp_rev = args.get("expected_revision").and_then(Value::as_u64);
                match personal_wealth_service::set_account_archived(
                    state,
                    &scope,
                    id,
                    action == "archive",
                    exp_rev,
                    ctx,
                )
                .await
                {
                    Ok(rec) => tool_ok(
                        format!("Account '{}' archived={}.", rec.account_id, rec.archived),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("account_id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                let exp_rev = args.get("expected_revision").and_then(Value::as_u64);
                match personal_wealth_service::delete_account(state, &scope, id, confirm, exp_rev, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Delete account '{id}': {deleted}."),
                        json!({ "deleted": deleted, "account_id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_wealth_accounts action '{action}'.")),
        },

        "manage_wealth_snapshots" => match action.as_str() {
            "list" => {
                let inc_arch = args.get("include_archived").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::list_snapshots(state, &scope, inc_arch).await {
                    Ok(list) => tool_ok(
                        format!("{} wealth snapshot(s).", list.len()),
                        json!({ "snapshots": list }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "create" => {
                let payload = args.get("snapshot").cloned().unwrap_or_else(|| json!({}));
                let input: CreateSnapshotInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid snapshot payload: {e}")),
                };
                match personal_wealth_service::create_snapshot(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Created snapshot '{}' ({}).", rec.snapshot_id, rec.as_of_date),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "archive" | "restore" => {
                let id = args.get("snapshot_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::set_snapshot_archived(state, &scope, id, action == "archive", ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Snapshot '{}' archived={}.", rec.snapshot_id, rec.archived),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("snapshot_id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::delete_snapshot(state, &scope, id, confirm, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Delete snapshot '{id}': {deleted}."),
                        json!({ "deleted": deleted, "snapshot_id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_wealth_snapshots action '{action}'.")),
        },

        "reconcile_wealth" => match action.as_str() {
            "revert" => {
                let audit_id = args.get("audit_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::revert_import(state, &scope, audit_id, ctx).await {
                    Ok(val) => tool_ok(format!("Reverted import audit '{audit_id}'."), val),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => match personal_wealth_service::compute_balance_sheet(state, &scope, &opts).await {
                Ok(bs) => tool_ok(
                    format!(
                        "Reconciliation inspection: {} inclusions, {} exclusions, {} control checks, {} ambiguous matches, {} unknown valuations.",
                        bs.inclusions.len(),
                        bs.exclusions.len(),
                        bs.control_checks.len(),
                        bs.ambiguous_matches.len(),
                        bs.unknown_value_count
                    ),
                    json!({
                        "manifest": bs.manifest,
                        "data_complete": bs.data_complete,
                        "subtotal_label": bs.subtotal_label,
                        "unknown_value_count": bs.unknown_value_count,
                        "control_checks": bs.control_checks,
                        "ambiguous_matches": bs.ambiguous_matches,
                        "exclusions": bs.exclusions,
                        "warnings": bs.warnings,
                    }),
                ),
                Err(e) => tool_err(api_err_text(e)),
            },
        },

        "import_wealth_snapshot" => match action.as_str() {
            "apply" => {
                let input = ImportApplyInput {
                    household_id: req_hh.map(ToString::to_string),
                    preview_id: args
                        .get("preview_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    confirm_apply: args
                        .get("confirm_apply")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    idempotency_key: args
                        .get("idempotency_key")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    expected_input_digest: args
                        .get("expected_input_digest")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    allow_removals: args
                        .get("allow_removals")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    confirm_removals: args
                        .get("confirm_removals")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                match personal_wealth_service::apply_import(state, &scope, &input, ctx).await {
                    Ok(resp) => tool_ok(resp.summary.clone(), serde_json::to_value(resp).unwrap_or(Value::Null)),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "revert" => {
                let audit_id = args.get("audit_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::revert_import(state, &scope, audit_id, ctx).await {
                    Ok(val) => tool_ok(format!("Reverted import '{audit_id}'."), val),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => {
                let mut clean_map = args.clone();
                clean_map.remove("action");
                clean_map.remove("dry_run");
                clean_map.remove("preview_id");
                clean_map.remove("confirm_apply");
                clean_map.remove("idempotency_key");
                clean_map.remove("expected_input_digest");
                clean_map.remove("allow_removals");
                clean_map.remove("confirm_removals");
                clean_map.remove("audit_id");
                let input: ImportPreviewInput = match serde_json::from_value(Value::Object(clean_map)) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid import preview arguments: {e}")),
                };
                match personal_wealth_service::preview_import(state, &scope, &input, ctx).await {
                    Ok(prev) => tool_ok(
                        format!(
                            "Preview '{}' ready ({} additions, {} updates, {} unchanged, {} skipped, {} warnings). Call action='apply' with confirm_apply=true to commit.",
                            prev.preview_id,
                            prev.diff.additions,
                            prev.diff.updates,
                            prev.diff.unchanged,
                            prev.diff.skipped_rows,
                            prev.diff.warnings.len()
                        ),
                        serde_json::to_value(prev).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
        },

        "manage_cashflows" => match action.as_str() {
            "list" => match personal_wealth_service::list_cashflows_bundle_json(state, &scope).await {
                Ok(val) => tool_ok("Loaded household cashflows, commitments, reserves, and rules.".into(), val),
                Err(e) => tool_err(api_err_text(e)),
            },
            "record" => {
                let payload = args.get("entry").cloned().unwrap_or_else(|| json!({}));
                let input: RecordCashflowInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid cashflow entry: {e}")),
                };
                match personal_wealth_service::upsert_cashflow_entry(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Recorded cashflow '{}' ({:?} {:.2} {}).", rec.entry_id, rec.kind, rec.amount, rec.currency),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "upsert_commitment" => {
                let payload = args.get("commitment").cloned().unwrap_or_else(|| json!({}));
                let input: UpsertCommitmentInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid commitment: {e}")),
                };
                match personal_wealth_service::upsert_commitment(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Saved commitment '{}'.", rec.name),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "upsert_reserve" => {
                let payload = args.get("reserve").cloned().unwrap_or_else(|| json!({}));
                let input: UpsertReserveInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid reserve policy: {e}")),
                };
                match personal_wealth_service::upsert_reserve(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Saved reserve '{}' ({:.2} {}).", rec.name, rec.target_amount, rec.currency),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "upsert_rule" => {
                let payload = args.get("rule").cloned().unwrap_or_else(|| json!({}));
                let input: UpsertCashflowRuleInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid rule: {e}")),
                };
                match personal_wealth_service::upsert_cashflow_rule(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Saved rule '{}'.", rec.name),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                let exp_rev = args.get("expected_revision").and_then(Value::as_u64);
                match personal_wealth_service::delete_cashflow_doc(state, &scope, id, confirm, exp_rev, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Deleted cashflow doc '{id}': {deleted}."),
                        json!({ "deleted": deleted, "id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_cashflows action '{action}'.")),
        },

        "analyze_cashflow" => match personal_wealth_service::compute_cashflow_analysis(state, &scope, &opts).await {
            Ok(res) => tool_ok(
                format!(
                    "Cashflow analysis ({} month(s), {:?}): avg income {:.2}, actual spend {:.2}, normalized spend {:.2}, avg saving {:.2} {}.",
                    res.months.len(),
                    res.entity_view,
                    res.average_monthly_income,
                    res.average_actual_spending,
                    res.average_normalized_spending,
                    res.average_saving,
                    res.reporting_currency
                ),
                serde_json::to_value(res).unwrap_or(Value::Null),
            ),
            Err(e) => tool_err(api_err_text(e)),
        },

        "get_liquidity_runway" => match personal_wealth_service::compute_runway(state, &scope, &opts).await {
            Ok(res) => tool_ok(
                format!(
                    "Liquidity runway: {} | Forward path: {}",
                    res.income_stop_explanation, res.projected_path_explanation
                ),
                serde_json::to_value(res).unwrap_or(Value::Null),
            ),
            Err(e) => tool_err(api_err_text(e)),
        },

        "create_financial_goal" => {
            let input: UpsertGoalInput = match serde_json::from_value(Value::Object(args.clone())) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid financial goal arguments: {e}")),
            };
            match personal_wealth_service::upsert_goal(state, &scope, &input, ctx).await {
                Ok(rec) => tool_ok(
                    format!("Created goal '{}' ({}, target {:.2} {}).", rec.name, rec.goal_id, rec.target_amount, rec.currency),
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ),
                Err(e) => tool_err(api_err_text(e)),
            }
        }

        "manage_financial_goals" => match action.as_str() {
            "list" => {
                let inc_arch = args.get("include_archived").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::list_goals(state, &scope, inc_arch).await {
                    Ok(list) => tool_ok(
                        format!("{} financial goal(s).", list.len()),
                        json!({ "goals": list }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "evaluate" => match personal_wealth_service::evaluate_household_goals(state, &scope, &opts).await {
                Ok(sum) => tool_ok(
                    format!(
                        "Evaluated {} goal(s): allocated {:.2} {}, uncovered today {:.2} {}.",
                        sum.assessments.len(),
                        sum.total_allocated_reporting,
                        sum.reporting_currency,
                        sum.total_uncovered_today_reporting,
                        sum.reporting_currency
                    ),
                    serde_json::to_value(sum).unwrap_or(Value::Null),
                ),
                Err(e) => tool_err(api_err_text(e)),
            },
            "update" => {
                let payload = args.get("goal").cloned().unwrap_or_else(|| json!({}));
                let mut input: UpsertGoalInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid goal payload: {e}")),
                };
                if let Some(gid) = args.get("goal_id").and_then(Value::as_str) {
                    input.goal_id = Some(gid.to_string());
                }
                match personal_wealth_service::upsert_goal(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Updated goal '{}' (rev {}).", rec.name, rec.revision),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "archive" | "restore" => {
                let id = args.get("goal_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::set_goal_archived(state, &scope, id, action == "archive", ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Goal '{}' archived={}.", rec.goal_id, rec.archived),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("goal_id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                let exp_rev = args.get("expected_revision").and_then(Value::as_u64);
                match personal_wealth_service::delete_goal(state, &scope, id, confirm, exp_rev, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Deleted goal '{id}': {deleted}."),
                        json!({ "deleted": deleted, "goal_id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_financial_goals action '{action}'.")),
        },

        "manage_wealth_plans" => match action.as_str() {
            "list" => {
                let inc_arch = args.get("include_archived").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::list_plans(state, &scope, inc_arch).await {
                    Ok(list) => tool_ok(
                        format!("{} wealth plan(s).", list.len()),
                        json!({ "plans": list }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "upsert" => {
                let payload = args.get("plan").cloned().unwrap_or_else(|| json!({}));
                let mut input: UpsertPlanInput = match serde_json::from_value(payload) {
                    Ok(v) => v,
                    Err(e) => return tool_err(format!("Invalid plan payload: {e}")),
                };
                if let Some(pid) = args.get("plan_id").and_then(Value::as_str) {
                    input.plan_id = Some(pid.to_string());
                }
                match personal_wealth_service::upsert_plan(state, &scope, &input, ctx).await {
                    Ok(rec) => tool_ok(
                        format!("Saved plan '{}' (v{}, rev {}).", rec.name, rec.version, rec.revision),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "compare" => {
                let base_id = args.get("baseline_plan_id").and_then(Value::as_str).unwrap_or("");
                let comp_id = args.get("comparison_plan_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::compare_household_plans(state, &scope, base_id, comp_id, &opts).await {
                    Ok(diff) => tool_ok(
                        format!(
                            "Compared '{}' vs '{}': terminal net worth delta {:+.2} {}.",
                            diff.baseline_name, diff.comparison_name, diff.terminal_net_worth_delta, diff.reporting_currency
                        ),
                        serde_json::to_value(diff).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("plan_id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                let exp_rev = args.get("expected_revision").and_then(Value::as_u64);
                match personal_wealth_service::delete_plan(state, &scope, id, confirm, exp_rev, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Deleted plan '{id}': {deleted}."),
                        json!({ "deleted": deleted, "plan_id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_wealth_plans action '{action}'.")),
        },

        "project_wealth" => {
            let input: ProjectWealthInput = match serde_json::from_value(Value::Object(args.clone())) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid project_wealth arguments: {e}")),
            };
            match personal_wealth_service::project_wealth(state, &scope, &input, ctx).await {
                Ok((res, saved_run_id)) => tool_ok(
                    format!(
                        "Deterministic projection ({} months): terminal nominal {:.2} {}, real {:.2}, zero-return {:.2}.",
                        res.horizon_months,
                        res.terminal_net_worth_nominal,
                        res.reporting_currency,
                        res.terminal_net_worth_real,
                        res.terminal_zero_return_net_worth
                    ),
                    json!({ "result": res, "saved_run_id": saved_run_id }),
                ),
                Err(e) => tool_err(api_err_text(e)),
            }
        }

        "simulate_wealth_paths" => {
            let mut clean = args.clone();
            clean.remove("household_id");
            let cfg: MonteCarloConfig = match serde_json::from_value(Value::Object(clean)) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid simulate_wealth_paths arguments: {e}")),
            };
            match personal_wealth_service::simulate_wealth_paths(state, &scope, &cfg, ctx).await {
                Ok((res, job, saved_run_id)) => tool_ok(
                    format!(
                        "Long-horizon MC ({}m x {} paths, seed {}): P10 {:.2}, P50 {:.2}, P90 {:.2} {}, joint goal success {:.1}%.",
                        res.horizon_months,
                        res.num_paths,
                        res.seed,
                        res.terminal_net_worth_p10_nominal,
                        res.terminal_net_worth_p50_nominal,
                        res.terminal_net_worth_p90_nominal,
                        res.reporting_currency,
                        res.joint_goal_success_probability * 100.0
                    ),
                    json!({ "result": res, "job": job, "saved_run_id": saved_run_id }),
                ),
                Err(e) => tool_err(api_err_text(e)),
            }
        }

        "stress_household" => {
            let mut clean = args.clone();
            clean.remove("household_id");
            let spec: HouseholdStressSpec = match serde_json::from_value(Value::Object(clean)) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid stress_household arguments: {e}")),
            };
            match personal_wealth_service::stress_household(state, &scope, &spec, ctx).await {
                Ok((res, saved_run_id)) => tool_ok(
                    format!(
                        "Household stress '{}': net worth {:.2} -> {:.2} {} ({:+.2}). {}",
                        res.scenario_name,
                        res.baseline_net_worth,
                        res.stressed_net_worth,
                        res.reporting_currency,
                        res.net_worth_change,
                        res.what_breaks_first
                    ),
                    json!({ "result": res, "saved_run_id": saved_run_id }),
                ),
                Err(e) => tool_err(api_err_text(e)),
            }
        }

        "optimize_goal_allocation" => {
            let mut clean = args.clone();
            clean.remove("household_id");
            let req: GoalAllocationRequest = match serde_json::from_value(Value::Object(clean)) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("Invalid optimize_goal_allocation arguments: {e}")),
            };
            match personal_wealth_service::propose_goal_allocation(state, &scope, &req, ctx).await {
                Ok((res, saved_run_id)) => tool_ok(
                    format!(
                        "Goal-aware allocation proposal: investable surplus {:.2} {}, certified={}, acceptance_blocked={}.",
                        res.investable_surplus_reporting,
                        res.reporting_currency,
                        res.certified,
                        res.acceptance_blocked
                    ),
                    json!({ "result": res, "saved_run_id": saved_run_id }),
                ),
                Err(e) => tool_err(api_err_text(e)),
            }
        }

        "get_wealth_insights" => match personal_wealth_service::compute_insights(state, &scope, &opts).await {
            Ok(res) => tool_ok(
                format!(
                    "{} deterministic wealth insight(s); headline: {}.",
                    res.insights.len(),
                    res.headline_issue
                        .as_ref()
                        .map(|h| h.title.as_str())
                        .unwrap_or("none")
                ),
                serde_json::to_value(res).unwrap_or(Value::Null),
            ),
            Err(e) => tool_err(api_err_text(e)),
        },

        "manage_wealth_runs" => match action.as_str() {
            "list" => {
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
                match personal_wealth_service::list_saved_runs(state, &scope, limit).await {
                    Ok(list) => tool_ok(
                        format!("{} saved wealth run(s).", list.len()),
                        json!({ "runs": list }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "get" => {
                let id = args.get("run_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::get_saved_run(state, &scope, id).await {
                    Ok(rec) => tool_ok(
                        format!("Saved run '{}' ({:?}).", rec.label, rec.kind),
                        serde_json::to_value(rec).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "replay" => {
                let id = args.get("run_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::replay_saved_run(state, &scope, id, ctx).await {
                    Ok(val) => tool_ok(format!("Replayed saved run '{id}'."), val),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "job_status" => {
                let jid = args.get("job_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::get_job_status(state, &scope, jid) {
                    Ok(job) => tool_ok(
                        format!("Job '{jid}': {:?} ({}%).", job.state, job.progress_pct),
                        serde_json::to_value(job).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "cancel_job" => {
                let jid = args.get("job_id").and_then(Value::as_str).unwrap_or("");
                match personal_wealth_service::cancel_job(state, &scope, jid) {
                    Ok(job) => tool_ok(
                        format!("Cancelled job '{jid}' -> {:?}.", job.state),
                        serde_json::to_value(job).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            "delete" => {
                let id = args.get("run_id").and_then(Value::as_str).unwrap_or("");
                let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
                match personal_wealth_service::delete_saved_run(state, &scope, id, confirm, ctx).await {
                    Ok(deleted) => tool_ok(
                        format!("Deleted run '{id}': {deleted}."),
                        json!({ "deleted": deleted, "run_id": id }),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
            _ => tool_err(format!("Unsupported manage_wealth_runs action '{action}'.")),
        },

        "export_wealth_report" => {
            if action == "restore" {
                let bundle = args.get("bundle").cloned().unwrap_or(Value::Null);
                match personal_wealth_service::restore_household_backup(state, &scope, &bundle, ctx).await {
                    Ok(sum) => tool_ok(
                        format!("Restored {} household document(s).", sum.total_restored),
                        serde_json::to_value(sum).unwrap_or(Value::Null),
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            } else {
                let fmt = args
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("json");
                match personal_wealth_service::export_wealth_report(state, &scope, &opts, fmt, ctx).await {
                    Ok((ct, _text, structured)) => tool_ok(
                        format!("Exported household wealth report ({fmt}, {ct})."),
                        structured,
                    ),
                    Err(e) => tool_err(api_err_text(e)),
                }
            }
        }

        other => tool_err(format!("Unknown personal wealth tool '{other}'.")),
    }
}
