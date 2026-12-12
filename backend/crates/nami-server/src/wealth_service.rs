//! Unified admin wealth-management service shared identically by HTTP routes (`/api/*`)
//! and the embedded OAuth 2.1 Streamable HTTP MCP server (`/mcp`).
//!
//! Architectural guarantee: neither the web frontend nor MCP ever implements parallel
//! financial math, valuation, aggregation, tag filtering, optimization, or reconciliation
//! logic. Both call these canonical functions over the same persistence store and engines.

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nami_core::calendar::latest_market_date;
use nami_core::instruments::builtin_instruments;
use nami_core::portfolio::{sample_portfolios, Portfolio, CASH_TICKER};
use nami_core::schemas::{
    PortfolioHoldingsMode, PortfolioOptimizeRequest, PortfolioOptimizeResponse,
    SavedPortfolioRecord,
};
use nami_core::traits::NoopProgress;
use nami_core::wealth::{
    effective_positions_for_portfolio, eval_tag_filter, resolve_static_group_portfolio_ids,
    validate_no_group_cycle, AllocationDriftResponse, AssetClass, GroupSnapshotRecord,
    HouseholdOptimizerConstraints, ImportedPositionCandidate, InstrumentRecord,
    PerformanceAnalyticsResponse, PortfolioGroupKind, PortfolioGroupRecord,
    PortfolioValuationResponse, PositionInputMode, PositionRecord, ReconciliationReport,
    ReverseStressRequest, ReverseStressResponse, RiskAnalyticsResponse, ShareRoundingMode,
    SyncProviderKind, TagCategory, TagFilterExpr, TagOverlapMode, TagRuleRecord, TransactionRecord,
    UnifiedPortfolioSelector, ValuationMethod, WhatIfAction,
};
use nami_data::{
    cross_fx_rate, evaluate_positions_mtm, parse_delimited_import, reconcile_positions, MtmOptions,
    PositionContext,
};
use nami_llm::{
    compute_book_reverse_stress, compute_book_risk_analytics, compute_stress_pack,
    optimize_portfolio_extended, OptimizePortfolioEngineRequest,
};
use nami_math::{
    compute_allocation_drift, compute_performance_analytics, ExecutablePlanInput,
    ExecutablePositionQuote, GroupWeightBound, PerformanceInput,
};

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, map_store_error, ApiError};
use crate::state::AppState;

/// Resolved positions + metadata from any `UnifiedPortfolioSelector`.
#[derive(Debug, Clone)]
pub struct ResolvedSelection {
    pub scope_label: String,
    pub scope_kind: String,
    pub reporting_currency: String,
    pub benchmark: Option<String>,
    pub member_portfolio_ids: Vec<String>,
    pub items: Vec<PositionContext>,
    pub hypothetical_nav_reporting: Option<f64>,
    pub include_proxies: bool,
    pub as_of_date: Option<NaiveDate>,
}

/// Apply all enabled auto-classification `TagRuleRecord`s to a position copy without
/// mutating persisted data.
fn apply_tag_rules(
    pos: &PositionRecord,
    portfolio_id: &str,
    portfolio_tags: &[String],
    rules: &[TagRuleRecord],
) -> Vec<String> {
    let mut tags = pos.tags.clone();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if eval_tag_filter(
            &rule.condition,
            pos,
            portfolio_id,
            portfolio_tags,
            &tags,
            None,
            None,
        ) {
            for t in &rule.assign_tags {
                if !tags.iter().any(|existing| existing.eq_ignore_ascii_case(t)) {
                    tags.push(t.clone());
                }
            }
        }
    }
    tags
}

/// Resolve any `UnifiedPortfolioSelector` server-side into deduplicated `PositionContext` items.
pub async fn resolve_selector(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
) -> std::result::Result<ResolvedSelection, ApiError> {
    let all_portfolios = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    let all_groups = state.store.list_groups().await.map_err(map_store_error)?;
    let tag_rules = state
        .store
        .list_tag_rules()
        .await
        .map_err(map_store_error)?;

    let by_pid: HashMap<&str, &SavedPortfolioRecord> =
        all_portfolios.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut scope_label = selector
        .portfolio_name
        .clone()
        .unwrap_or_else(|| "Selected Scope".to_string());
    let scope_kind: String;
    let mut default_ccy = "USD".to_string();
    let mut benchmark: Option<String> = None;
    let mut hypothetical_nav: Option<f64> = None;
    let mut active_filter = selector.tag_filter.clone();
    let mut candidate_portfolios: Vec<&SavedPortfolioRecord> = Vec::new();
    let mut seen_pids: HashSet<String> = HashSet::new();

    let push_pf = |p: &'static str, _: ()| p;
    let _ = push_pf;

    // 1. Dynamic or Static Portfolio Group
    let group_id = selector
        .group_id
        .as_deref()
        .or(selector.dynamic_group_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(gid) = group_id {
        let group = all_groups
            .iter()
            .find(|g| g.id == gid)
            .ok_or_else(|| ApiError::not_found(format!("Portfolio group '{gid}' not found.")))?;
        scope_label = group.name.clone();
        default_ccy = group.reporting_currency.clone();
        benchmark = group.benchmark.clone();
        match group.kind {
            PortfolioGroupKind::Static => {
                scope_kind = "group".to_string();
                let leaf_ids = resolve_static_group_portfolio_ids(group, &all_groups);
                for pid in leaf_ids {
                    if seen_pids.insert(pid.clone()) {
                        if let Some(&pf) = by_pid.get(pid.as_str()) {
                            if !pf.archived {
                                candidate_portfolios.push(pf);
                            }
                        }
                    }
                }
            }
            PortfolioGroupKind::Dynamic => {
                scope_kind = "dynamic_group".to_string();
                let excluded: HashSet<&str> = group
                    .excluded_portfolio_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
                for pf in &all_portfolios {
                    if !pf.archived
                        && !excluded.contains(pf.id.as_str())
                        && seen_pids.insert(pf.id.clone())
                    {
                        candidate_portfolios.push(pf);
                    }
                }
                if let Some(ref rule) = group.dynamic_rule {
                    active_filter = match active_filter {
                        Some(extra) => Some(TagFilterExpr::And {
                            clauses: vec![rule.clone(), extra],
                        }),
                        None => Some(rule.clone()),
                    };
                }
            }
        }
    } else if let Some(pid) = selector
        .portfolio_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pf = by_pid
            .get(pid)
            .copied()
            .ok_or_else(|| ApiError::not_found(format!("Saved portfolio '{pid}' not found.")))?;
        scope_label = pf.name.clone();
        scope_kind = "portfolio".to_string();
        if let Some(ref ccy) = pf.reporting_currency {
            default_ccy = ccy.clone();
        }
        benchmark = pf.benchmark.clone();
        hypothetical_nav = pf.default_nav;
        seen_pids.insert(pf.id.clone());
        candidate_portfolios.push(pf);
    } else if !selector.portfolio_ids.is_empty() {
        scope_kind = "multi_portfolio".to_string();
        let mut names = Vec::new();
        for pid in &selector.portfolio_ids {
            if seen_pids.insert(pid.clone()) {
                if let Some(&pf) = by_pid.get(pid.as_str()) {
                    names.push(pf.name.clone());
                    if benchmark.is_none() {
                        benchmark = pf.benchmark.clone();
                    }
                    if let Some(ref ccy) = pf.reporting_currency {
                        default_ccy = ccy.clone();
                    }
                    candidate_portfolios.push(pf);
                }
            }
        }
        if candidate_portfolios.is_empty() {
            return Err(ApiError::not_found(
                "None of the requested portfolio_ids were found.",
            ));
        }
        if selector.portfolio_name.is_none() {
            scope_label = names.join(" + ");
        }
    } else if let Some(ref custom_h) = selector.portfolio_holdings {
        // Hypothetical weight book directly provided
        scope_kind = "hypothetical".to_string();
        let now = Utc::now();
        let items: Vec<PositionContext> = custom_h
            .iter()
            .map(|(t, &w)| PositionContext {
                portfolio_id: "hypothetical".to_string(),
                portfolio_name: scope_label.clone(),
                portfolio_tags: Vec::new(),
                position: PositionRecord::from_legacy_entry(
                    "hypothetical",
                    t,
                    w,
                    PortfolioHoldingsMode::Weights,
                    None,
                    Some(&scope_label),
                    now,
                ),
            })
            .collect();
        return Ok(ResolvedSelection {
            scope_label,
            scope_kind,
            reporting_currency: selector
                .reporting_currency
                .clone()
                .unwrap_or(default_ccy)
                .to_ascii_uppercase(),
            benchmark,
            member_portfolio_ids: Vec::new(),
            items,
            hypothetical_nav_reporting: Some(100_000.0),
            include_proxies: selector.include_proxies,
            as_of_date: selector.as_of_date,
        });
    } else if let Some(pkey) = selector
        .portfolio_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(rest) = pkey.strip_prefix("saved:") {
            let mut sub = selector.clone();
            sub.portfolio_id = Some(rest.to_string());
            sub.portfolio_key = None;
            return Box::pin(resolve_selector(state, &sub)).await;
        }
        if let Some(rest) = pkey.strip_prefix("group:") {
            let mut sub = selector.clone();
            sub.group_id = Some(rest.to_string());
            sub.portfolio_key = None;
            return Box::pin(resolve_selector(state, &sub)).await;
        }
        let samples = sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
        let sample = samples
            .get(pkey)
            .ok_or_else(|| ApiError::not_found(format!("Unknown portfolio_key '{pkey}'.")))?;
        let now = Utc::now();
        let items: Vec<PositionContext> = sample
            .holdings
            .iter()
            .map(|(t, &w)| PositionContext {
                portfolio_id: pkey.to_string(),
                portfolio_name: sample.name.clone(),
                portfolio_tags: Vec::new(),
                position: PositionRecord::from_legacy_entry(
                    pkey,
                    t,
                    w,
                    PortfolioHoldingsMode::Weights,
                    None,
                    Some(&sample.name),
                    now,
                ),
            })
            .collect();
        return Ok(ResolvedSelection {
            scope_label: sample.name.clone(),
            scope_kind: "sample".to_string(),
            reporting_currency: selector
                .reporting_currency
                .clone()
                .unwrap_or_else(|| "USD".to_string())
                .to_ascii_uppercase(),
            benchmark: sample.benchmark.clone(),
            member_portfolio_ids: Vec::new(),
            items,
            hypothetical_nav_reporting: Some(100_000.0),
            include_proxies: selector.include_proxies,
            as_of_date: selector.as_of_date,
        });
    } else if selector.tag_filter.is_some() || !selector.position_ids.is_empty() {
        scope_kind = "tag_filter".to_string();
        if selector.portfolio_name.is_none() {
            scope_label = "Filtered Holdings".to_string();
        }
        for pf in &all_portfolios {
            if !pf.archived && seen_pids.insert(pf.id.clone()) {
                candidate_portfolios.push(pf);
            }
        }
    } else {
        // Default: active non-archived portfolios (or default group if configured).
        if let Some(def_g) = all_groups.iter().find(|g| g.is_default && !g.archived) {
            let mut sub = selector.clone();
            sub.group_id = Some(def_g.id.clone());
            return Box::pin(resolve_selector(state, &sub)).await;
        }
        if let Some(def_p) = all_portfolios.iter().find(|p| p.is_default && !p.archived) {
            let mut sub = selector.clone();
            sub.portfolio_id = Some(def_p.id.clone());
            return Box::pin(resolve_selector(state, &sub)).await;
        }
        scope_kind = "all_saved".to_string();
        scope_label = "All Saved Portfolios".to_string();
        for pf in &all_portfolios {
            if !pf.archived && seen_pids.insert(pf.id.clone()) {
                candidate_portfolios.push(pf);
            }
        }
    }

    let pos_id_filter: HashSet<&str> = selector.position_ids.iter().map(String::as_str).collect();
    let mut items: Vec<PositionContext> = Vec::new();
    let mut member_ids: Vec<String> = Vec::new();
    let mut seen_pos_ids: HashSet<(String, String)> = HashSet::new();

    for pf in candidate_portfolios {
        // Optional snapshot override for single-portfolio selection
        let positions: Vec<PositionRecord> = if let Some(ref snap_id) = selector.snapshot_id {
            if let Some(snap) = state
                .store
                .get_snapshot(&pf.id, snap_id)
                .await
                .map_err(map_store_error)?
            {
                snap.holdings
                    .iter()
                    .map(|(t, &w)| {
                        PositionRecord::from_legacy_entry(
                            &pf.id,
                            t,
                            w,
                            PortfolioHoldingsMode::Weights,
                            pf.owner_label.as_deref(),
                            pf.account.as_deref().or(Some(pf.name.as_str())),
                            snap.created_at,
                        )
                    })
                    .collect()
            } else {
                effective_positions_for_portfolio(pf)
            }
        } else {
            effective_positions_for_portfolio(pf)
        };

        let mut added_any = false;
        for mut pos in positions {
            if !pos_id_filter.is_empty() && !pos_id_filter.contains(pos.position_id.as_str()) {
                continue;
            }
            if !seen_pos_ids.insert((pf.id.clone(), pos.position_id.clone())) {
                continue;
            }
            // Inherit portfolio-level metadata when absent on the position
            if pos.account.is_none() {
                pos.account = pf.account.clone().or_else(|| Some(pf.name.clone()));
            }
            if pos.brokerage.is_none() {
                pos.brokerage = pf.brokerage.clone();
            }
            if pos.owner_label.is_none() {
                pos.owner_label = pf.owner_label.clone();
            }
            if pos.tax_wrapper.is_none() {
                pos.tax_wrapper = pf.tax_wrapper.clone();
            }
            let effective_tags = apply_tag_rules(&pos, &pf.id, &pf.tags, &tag_rules);
            pos.tags = effective_tags;

            if let Some(ref filter) = active_filter {
                if !eval_tag_filter(filter, &pos, &pf.id, &pf.tags, &[], None, None) {
                    continue;
                }
            }
            items.push(PositionContext {
                portfolio_id: pf.id.clone(),
                portfolio_name: pf.name.clone(),
                portfolio_tags: pf.tags.clone(),
                position: pos,
            });
            added_any = true;
        }
        if added_any {
            member_ids.push(pf.id.clone());
        }
    }

    let reporting_currency = selector
        .reporting_currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(|| default_ccy.to_ascii_uppercase());

    Ok(ResolvedSelection {
        scope_label,
        scope_kind,
        reporting_currency,
        benchmark,
        member_portfolio_ids: member_ids,
        items,
        hypothetical_nav_reporting: hypothetical_nav,
        include_proxies: selector.include_proxies,
        as_of_date: selector.as_of_date,
    })
}

/// Evaluate complete multicurrency MTM valuation for any `UnifiedPortfolioSelector`.
pub async fn evaluate_selector_mtm(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    manual_fx_usd_per_unit: HashMap<String, f64>,
) -> std::result::Result<(ResolvedSelection, PortfolioValuationResponse), ApiError> {
    let resolved = resolve_selector(state, selector).await?;
    let custom_instruments = state
        .store
        .list_instruments()
        .await
        .map_err(map_store_error)?;
    let transactions = state
        .store
        .list_transactions(None)
        .await
        .map_err(map_store_error)?;
    let member_set: HashSet<&str> = resolved
        .member_portfolio_ids
        .iter()
        .map(String::as_str)
        .collect();
    let scoped_txs: Vec<TransactionRecord> = transactions
        .into_iter()
        .filter(|t| member_set.is_empty() || member_set.contains(t.portfolio_id.as_str()))
        .collect();

    let opts = MtmOptions {
        reporting_currency: resolved.reporting_currency.clone(),
        as_of_date: resolved.as_of_date.unwrap_or_else(latest_market_date),
        scope_label: resolved.scope_label.clone(),
        scope_kind: resolved.scope_kind.clone(),
        include_proxies: resolved.include_proxies,
        hypothetical_nav_reporting: resolved.hypothetical_nav_reporting,
        manual_fx_usd_per_unit,
    };

    let val = evaluate_positions_mtm(
        &resolved.items,
        &custom_instruments,
        &scoped_txs,
        state.deps.market.as_ref(),
        &opts,
    )
    .await
    .map_err(map_free_engine_error)?;

    Ok((resolved, val))
}

/// Build an analytical `Portfolio` from a `PortfolioValuationResponse`'s `risk_weights`.
pub fn risk_portfolio_from_valuation(
    val: &PortfolioValuationResponse,
    benchmark: Option<String>,
) -> std::result::Result<Portfolio, ApiError> {
    if val.risk_weights.is_empty() {
        return Err(ApiError::bad_request(
            "No risk-modeled holdings exist in this selection (add market tickers or risk proxies to run factor/stress/optimizer analytics).",
        ));
    }
    let sum: f64 = val.risk_weights.values().sum();
    let normalized: IndexMap<String, f64> = if sum.abs() > 1e-6 {
        val.risk_weights
            .iter()
            .map(|(k, &v)| (k.clone(), v / sum))
            .collect()
    } else {
        val.risk_weights.clone()
    };
    Portfolio::new(
        val.scope_label.clone(),
        format!("Resolved {} ({})", val.scope_kind, val.reporting_currency),
        normalized,
        benchmark,
    )
    .map_err(|e| ApiError::bad_request(e.to_string()))
}

// ============================================================================
// Position CRUD & Portfolio Lifecycle Helpers (Phases 2 & 3)
// ============================================================================

fn sync_legacy_maps_from_positions(record: &mut SavedPortfolioRecord) {
    if record.positions.is_empty() {
        return;
    }
    let all_weights = record
        .positions
        .iter()
        .all(|p| p.input_mode == PositionInputMode::Weight);
    if all_weights {
        record.holdings_mode = PortfolioHoldingsMode::Weights;
        let mut h = IndexMap::new();
        for p in &record.positions {
            *h.entry(p.ticker.to_ascii_uppercase()).or_insert(0.0) += p.quantity;
        }
        record.holdings = h;
        record.position_quantities = None;
    } else {
        record.holdings_mode = PortfolioHoldingsMode::Shares;
        let mut q = IndexMap::new();
        for p in &record.positions {
            let key = if p.ticker.trim().is_empty() {
                p.instrument_name.clone()
            } else {
                p.ticker.to_ascii_uppercase()
            };
            *q.entry(key).or_insert(0.0) += p.quantity;
        }
        record.position_quantities = Some(q);
    }
}

pub async fn upsert_portfolio_position(
    state: &AppState,
    portfolio_id: &str,
    mut position: PositionRecord,
    ctx: Option<&RequestContext>,
) -> std::result::Result<SavedPortfolioRecord, ApiError> {
    let mut rec = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{portfolio_id}' not found."))
        })?;

    if rec.positions.is_empty() {
        rec.positions = effective_positions_for_portfolio(&rec);
    }
    if position.position_id.trim().is_empty() {
        position.position_id = format!(
            "pos_{}_{}",
            Utc::now().timestamp_millis(),
            rec.positions.len() + 1
        );
    }
    position.updated_at = Utc::now();

    if let Some(existing) = rec
        .positions
        .iter_mut()
        .find(|p| p.position_id == position.position_id)
    {
        *existing = position;
    } else {
        rec.positions.push(position);
    }
    sync_legacy_maps_from_positions(&mut rec);
    rec.updated_at = Some(Utc::now());

    state
        .store
        .update_portfolio(portfolio_id, &rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "portfolio.position.upsert",
            "portfolio",
            Some(portfolio_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn remove_portfolio_position(
    state: &AppState,
    portfolio_id: &str,
    position_id: &str,
    ctx: Option<&RequestContext>,
) -> std::result::Result<SavedPortfolioRecord, ApiError> {
    let mut rec = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{portfolio_id}' not found."))
        })?;

    if rec.positions.is_empty() {
        rec.positions = effective_positions_for_portfolio(&rec);
    }
    let before = rec.positions.len();
    rec.positions.retain(|p| p.position_id != position_id);
    if rec.positions.len() == before {
        return Err(ApiError::not_found(format!(
            "Position '{position_id}' not found in portfolio '{portfolio_id}'."
        )));
    }
    sync_legacy_maps_from_positions(&mut rec);
    rec.updated_at = Some(Utc::now());

    state
        .store
        .update_portfolio(portfolio_id, &rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "portfolio.position.delete",
            "portfolio",
            Some(portfolio_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn duplicate_portfolio(
    state: &AppState,
    portfolio_id: &str,
    new_name: Option<String>,
    ctx: Option<&RequestContext>,
) -> std::result::Result<SavedPortfolioRecord, ApiError> {
    let src = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{portfolio_id}' not found."))
        })?;
    let now = Utc::now();
    let mut copy = src.clone();
    copy.id = String::new();
    copy.name = new_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} (Copy)", src.name));
    copy.is_default = false;
    copy.created_at = now;
    copy.updated_at = Some(now);
    let id = state
        .store
        .create_portfolio(&copy)
        .await
        .map_err(map_store_error)?;
    copy.id = id.clone();
    state
        .audit("portfolio.duplicate", "portfolio", Some(id), ctx)
        .await;
    Ok(copy)
}

pub async fn set_portfolio_archived(
    state: &AppState,
    portfolio_id: &str,
    archived: bool,
    ctx: Option<&RequestContext>,
) -> std::result::Result<SavedPortfolioRecord, ApiError> {
    let mut rec = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{portfolio_id}' not found."))
        })?;
    rec.archived = archived;
    rec.updated_at = Some(Utc::now());
    state
        .store
        .update_portfolio(portfolio_id, &rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            if archived {
                "portfolio.archive"
            } else {
                "portfolio.restore"
            },
            "portfolio",
            Some(portfolio_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

// ============================================================================
// Portfolio Groups (Phase 3)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupUpsertInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: PortfolioGroupKind,
    #[serde(default)]
    pub member_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub member_group_ids: Vec<String>,
    #[serde(default)]
    pub excluded_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub dynamic_rule: Option<TagFilterExpr>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub objectives: String,
    #[serde(default)]
    pub risk_limits: IndexMap<String, f64>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub optimization_constraints: Option<Value>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub archived: bool,
}

pub async fn create_portfolio_group(
    state: &AppState,
    input: GroupUpsertInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PortfolioGroupRecord, ApiError> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("Group name cannot be empty."));
    }
    let all_groups = state.store.list_groups().await.map_err(map_store_error)?;
    validate_no_group_cycle("__new__", &input.member_group_ids, &all_groups)
        .map_err(ApiError::bad_request)?;

    let now = Utc::now();
    let mut rec = PortfolioGroupRecord {
        id: String::new(),
        name,
        description: input.description.trim().to_string(),
        kind: input.kind,
        member_portfolio_ids: input.member_portfolio_ids,
        member_group_ids: input.member_group_ids,
        excluded_portfolio_ids: input.excluded_portfolio_ids,
        dynamic_rule: input.dynamic_rule,
        benchmark: input.benchmark,
        reporting_currency: input
            .reporting_currency
            .unwrap_or_else(|| "USD".to_string())
            .to_ascii_uppercase(),
        objectives: input.objectives,
        risk_limits: input.risk_limits,
        tags: input.tags,
        optimization_constraints: input.optimization_constraints,
        is_default: input.is_default,
        sort_order: input.sort_order,
        archived: input.archived,
        created_at: now,
        updated_at: now,
    };
    let id = state
        .store
        .create_group(&rec)
        .await
        .map_err(map_store_error)?;
    rec.id = id.clone();
    state
        .audit("group.create", "portfolio_group", Some(id), ctx)
        .await;
    Ok(rec)
}

pub async fn update_portfolio_group(
    state: &AppState,
    group_id: &str,
    input: GroupUpsertInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<PortfolioGroupRecord, ApiError> {
    let existing = state
        .store
        .get_group(group_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Portfolio group '{group_id}' not found.")))?;
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("Group name cannot be empty."));
    }
    let all_groups = state.store.list_groups().await.map_err(map_store_error)?;
    validate_no_group_cycle(group_id, &input.member_group_ids, &all_groups)
        .map_err(ApiError::bad_request)?;

    let rec = PortfolioGroupRecord {
        id: group_id.to_string(),
        name,
        description: input.description.trim().to_string(),
        kind: input.kind,
        member_portfolio_ids: input.member_portfolio_ids,
        member_group_ids: input.member_group_ids,
        excluded_portfolio_ids: input.excluded_portfolio_ids,
        dynamic_rule: input.dynamic_rule,
        benchmark: input.benchmark,
        reporting_currency: input
            .reporting_currency
            .unwrap_or(existing.reporting_currency)
            .to_ascii_uppercase(),
        objectives: input.objectives,
        risk_limits: input.risk_limits,
        tags: input.tags,
        optimization_constraints: input.optimization_constraints,
        is_default: input.is_default,
        sort_order: input.sort_order,
        archived: input.archived,
        created_at: existing.created_at,
        updated_at: Utc::now(),
    };
    state
        .store
        .update_group(group_id, &rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "group.update",
            "portfolio_group",
            Some(group_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn save_group_snapshot_now(
    state: &AppState,
    group_id: &str,
    notes: String,
    ctx: Option<&RequestContext>,
) -> std::result::Result<GroupSnapshotRecord, ApiError> {
    let selector = UnifiedPortfolioSelector {
        group_id: Some(group_id.to_string()),
        include_proxies: true,
        ..Default::default()
    };
    let (_, val) = evaluate_selector_mtm(state, &selector, HashMap::new()).await?;
    let mut rec = GroupSnapshotRecord {
        id: String::new(),
        group_id: group_id.to_string(),
        as_of_date: latest_market_date(),
        reporting_currency: val.reporting_currency.clone(),
        nav: val.nav,
        gross_assets: val.gross_assets,
        total_liabilities: val.total_liabilities,
        member_portfolio_ids: val.member_portfolio_ids.clone(),
        holdings: val.risk_weights.clone(),
        notes,
        created_at: Utc::now(),
    };
    let sid = state
        .store
        .save_group_snapshot(group_id, &rec)
        .await
        .map_err(map_store_error)?;
    rec.id = sid.clone();
    state
        .audit("group.snapshot.save", "group_snapshot", Some(sid), ctx)
        .await;
    Ok(rec)
}

// ============================================================================
// Tags & Overlapping Analytical Modes (Phase 4)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagAnalyticsRow {
    pub tag: String,
    pub mode: TagOverlapMode,
    pub position_count: usize,
    pub value_reporting: f64,
    pub weight_of_nav: f64,
    pub daily_pnl_reporting: f64,
    pub unrealized_pnl_reporting: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagAnalyticsResponse {
    pub scope_label: String,
    pub reporting_currency: String,
    pub mode: TagOverlapMode,
    pub consolidated_nav: f64,
    pub sum_of_tag_weights: f64,
    pub untagged_position_count: usize,
    pub untagged_value_reporting: f64,
    pub explanation: String,
    pub rows: Vec<TagAnalyticsRow>,
}

pub async fn analyze_holdings_by_tags(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    mode: TagOverlapMode,
    category_prefix: Option<&str>,
) -> std::result::Result<TagAnalyticsResponse, ApiError> {
    let (_, val) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let nav = val.nav;
    let denom = nav.abs().max(1e-9);
    let prefix_low = category_prefix
        .map(|s| format!("{}:", s.trim().to_ascii_lowercase()))
        .filter(|s| s.len() > 1);

    let mut buckets: IndexMap<String, (usize, f64, f64, f64)> = IndexMap::new();
    let mut untagged_cnt = 0_usize;
    let mut untagged_val = 0.0_f64;

    for pos in &val.positions {
        let mv = pos.reporting_market_value.unwrap_or(0.0);
        let dp = pos.daily_pnl_reporting.unwrap_or(0.0);
        let up = pos.unrealized_pnl_reporting.unwrap_or(0.0);
        let matching_tags: Vec<String> = pos
            .tags
            .iter()
            .filter(|t| match &prefix_low {
                Some(pre) => t.trim().to_ascii_lowercase().starts_with(pre),
                None => true,
            })
            .cloned()
            .collect();

        if matching_tags.is_empty() {
            untagged_cnt += 1;
            untagged_val += mv;
            continue;
        }

        match mode {
            TagOverlapMode::OverlappingThematic | TagOverlapMode::UniqueConsolidated => {
                for t in matching_tags {
                    let e = buckets.entry(t).or_insert((0, 0.0, 0.0, 0.0));
                    e.0 += 1;
                    e.1 += mv;
                    e.2 += dp;
                    e.3 += up;
                }
            }
            TagOverlapMode::MutuallyExclusive => {
                let primary = matching_tags[0].clone();
                let e = buckets.entry(primary).or_insert((0, 0.0, 0.0, 0.0));
                e.0 += 1;
                e.1 += mv;
                e.2 += dp;
                e.3 += up;
            }
            TagOverlapMode::Fractional => {
                let frac = 1.0 / (matching_tags.len() as f64);
                for t in matching_tags {
                    let e = buckets.entry(t).or_insert((0, 0.0, 0.0, 0.0));
                    e.0 += 1;
                    e.1 += mv * frac;
                    e.2 += dp * frac;
                    e.3 += up * frac;
                }
            }
        }
    }

    let mut rows: Vec<TagAnalyticsRow> = buckets
        .into_iter()
        .map(|(tag, (cnt, mv, dp, up))| TagAnalyticsRow {
            tag,
            mode,
            position_count: cnt,
            value_reporting: mv,
            weight_of_nav: mv / denom,
            daily_pnl_reporting: dp,
            unrealized_pnl_reporting: up,
        })
        .collect();
    rows.sort_by(|a, b| b.value_reporting.abs().total_cmp(&a.value_reporting.abs()));
    let sum_w: f64 = rows.iter().map(|r| r.weight_of_nav).sum();

    let explanation = match mode {
        TagOverlapMode::OverlappingThematic | TagOverlapMode::UniqueConsolidated => {
            if sum_w > 1.005 {
                format!(
                    "Thematic tag exposures sum to {:.1}% (> 100%) because individual positions carry multiple overlapping tags; consolidated NAV ({:.2} {}) never double-counts holdings.",
                    sum_w * 100.0,
                    nav,
                    val.reporting_currency
                )
            } else {
                "Each tag reflects total exposure of matching positions without double-counting consolidated NAV.".to_string()
            }
        }
        TagOverlapMode::MutuallyExclusive => {
            "Each position is assigned exclusively to its first matching tag so bucket weights do not overlap.".to_string()
        }
        TagOverlapMode::Fractional => {
            "Multi-tagged positions are split evenly across their matching tags (1/k each) so tagged weights sum to total tagged capital.".to_string()
        }
    };

    Ok(TagAnalyticsResponse {
        scope_label: val.scope_label,
        reporting_currency: val.reporting_currency,
        mode,
        consolidated_nav: nav,
        sum_of_tag_weights: sum_w,
        untagged_position_count: untagged_cnt,
        untagged_value_reporting: untagged_val,
        explanation,
        rows,
    })
}

pub async fn merge_tags_across_workspace(
    state: &AppState,
    source_tag: &str,
    target_tag: &str,
    ctx: Option<&RequestContext>,
) -> std::result::Result<usize, ApiError> {
    let src = source_tag.trim();
    let dst = target_tag.trim();
    if src.is_empty() || dst.is_empty() || src.eq_ignore_ascii_case(dst) {
        return Err(ApiError::bad_request(
            "Provide distinct non-empty source_tag and target_tag.",
        ));
    }
    let mut updated_portfolios = 0_usize;
    let portfolios = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    for mut pf in portfolios {
        let mut changed = false;
        let rewrite = |tags: &mut Vec<String>, ch: &mut bool| {
            let mut has_src = false;
            tags.retain(|t| {
                if t.eq_ignore_ascii_case(src) {
                    has_src = true;
                    false
                } else {
                    true
                }
            });
            if has_src {
                *ch = true;
                if !tags.iter().any(|t| t.eq_ignore_ascii_case(dst)) {
                    tags.push(dst.to_string());
                }
            }
        };
        rewrite(&mut pf.tags, &mut changed);
        for pos in &mut pf.positions {
            rewrite(&mut pos.tags, &mut changed);
        }
        if changed {
            pf.updated_at = Some(Utc::now());
            state
                .store
                .update_portfolio(&pf.id, &pf)
                .await
                .map_err(map_store_error)?;
            updated_portfolios += 1;
        }
    }
    // Remove old tag definition if it exists by name/id
    for td in state.store.list_tags().await.map_err(map_store_error)? {
        if td.name.eq_ignore_ascii_case(src) || td.id == src {
            let _ = state.store.delete_tag(&td.id).await;
        }
    }
    state
        .audit("tags.merge", "tag", Some(dst.to_string()), ctx)
        .await;
    Ok(updated_portfolios)
}

pub async fn bulk_assign_tags_to_positions(
    state: &AppState,
    portfolio_id: &str,
    position_ids: &[String],
    add_tags: &[String],
    remove_tags: &[String],
    ctx: Option<&RequestContext>,
) -> std::result::Result<SavedPortfolioRecord, ApiError> {
    let mut rec = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{portfolio_id}' not found."))
        })?;
    if rec.positions.is_empty() {
        rec.positions = effective_positions_for_portfolio(&rec);
    }
    let id_set: HashSet<&str> = position_ids.iter().map(String::as_str).collect();
    for pos in &mut rec.positions {
        if !id_set.is_empty() && !id_set.contains(pos.position_id.as_str()) {
            continue;
        }
        for rem in remove_tags {
            pos.tags.retain(|t| !t.eq_ignore_ascii_case(rem.trim()));
        }
        for add in add_tags {
            let clean = add.trim();
            if !clean.is_empty() && !pos.tags.iter().any(|t| t.eq_ignore_ascii_case(clean)) {
                pos.tags.push(clean.to_string());
            }
        }
        pos.updated_at = Utc::now();
    }
    rec.updated_at = Some(Utc::now());
    state
        .store
        .update_portfolio(portfolio_id, &rec)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "tags.bulk_assign",
            "portfolio",
            Some(portfolio_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

// ============================================================================
// Instrument Catalog & Performance & Risk & Stress Matrix (Phases 6, 8, 9, 10)
// ============================================================================

pub async fn list_merged_instruments(
    state: &AppState,
) -> std::result::Result<Vec<InstrumentRecord>, ApiError> {
    let mut catalog = builtin_instruments();
    let custom = state
        .store
        .list_instruments()
        .await
        .map_err(map_store_error)?;
    for c in custom {
        if let Some(slot) = catalog
            .iter_mut()
            .find(|b| b.instrument_id == c.instrument_id)
        {
            *slot = c;
        } else {
            catalog.push(c);
        }
    }
    Ok(catalog)
}

pub async fn compute_selector_performance(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
) -> std::result::Result<PerformanceAnalyticsResponse, ApiError> {
    let (resolved, val) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let all_txs = state
        .store
        .list_transactions(None)
        .await
        .map_err(map_store_error)?;
    let member_set: HashSet<&str> = resolved
        .member_portfolio_ids
        .iter()
        .map(String::as_str)
        .collect();
    let scoped_txs: Vec<TransactionRecord> = all_txs
        .into_iter()
        .filter(|t| member_set.is_empty() || member_set.contains(t.portfolio_id.as_str()))
        .collect();

    let mut nav_obs: Vec<(NaiveDate, f64)> = Vec::new();
    if let Some(ref gid) = selector.group_id {
        let gsnaps = state
            .store
            .list_group_snapshots(gid)
            .await
            .map_err(map_store_error)?;
        for s in gsnaps {
            nav_obs.push((s.as_of_date, s.nav));
        }
    }

    let mut usd_per_unit: HashMap<String, f64> = HashMap::new();
    let rep_ccy = val.reporting_currency.to_ascii_uppercase();
    // Derive approximate usd_per_unit from val.fx_rates_to_reporting
    let usd_to_rep = val.fx_rates_to_reporting.get("USD").copied().unwrap_or(1.0);
    usd_per_unit.insert("USD".to_string(), 1.0);
    for (ccy, &rate_to_rep) in &val.fx_rates_to_reporting {
        if usd_to_rep > 0.0 && rate_to_rep > 0.0 {
            usd_per_unit.insert(ccy.to_ascii_uppercase(), rate_to_rep / usd_to_rep);
        }
    }
    if !usd_per_unit.contains_key(&rep_ccy) && usd_to_rep > 0.0 {
        usd_per_unit.insert(rep_ccy.clone(), 1.0 / usd_to_rep);
    }

    let as_of = resolved.as_of_date.unwrap_or_else(latest_market_date);
    let resp = compute_performance_analytics(&PerformanceInput {
        scope_label: &val.scope_label,
        reporting_currency: &val.reporting_currency,
        as_of_date: as_of,
        current_valuation: Some(&val),
        transactions: &scoped_txs,
        nav_observations: &nav_obs,
        usd_per_unit: &usd_per_unit,
        benchmark_series: None,
    });
    Ok(resp)
}

pub async fn compute_selector_risk(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    var_horizon_weeks: f64,
) -> std::result::Result<RiskAnalyticsResponse, ApiError> {
    let (resolved, val) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let risk_book = risk_portfolio_from_valuation(&val, resolved.benchmark)?;
    compute_book_risk_analytics(
        &state.deps,
        &risk_book,
        &val.reporting_currency,
        resolved.as_of_date,
        Some(&val),
        var_horizon_weeks,
    )
    .await
    .map_err(map_free_engine_error)
}

pub async fn run_selector_reverse_stress(
    state: &AppState,
    req: &ReverseStressRequest,
) -> std::result::Result<ReverseStressResponse, ApiError> {
    let (resolved, val) = evaluate_selector_mtm(state, &req.selector, HashMap::new()).await?;
    let risk_book = risk_portfolio_from_valuation(&val, resolved.benchmark)?;
    let liquid_assets = val.liquidity.immediate_cash
        + val.liquidity.cash_equivalents
        + val.liquidity.liquid_investments;
    compute_book_reverse_stress(
        &state.deps,
        &risk_book,
        &val.reporting_currency,
        Some(val.nav),
        Some(liquid_assets),
        req.target_loss_pct,
        req.target_loss_reporting,
        req.horizon_weeks,
        &req.allowed_factors,
        resolved.as_of_date,
    )
    .await
    .map_err(map_free_engine_error)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StressMatrixCell {
    pub scenario_key: String,
    pub scenario_name: String,
    pub pnl_pct: f64,
    pub pnl_reporting: f64,
    pub stressed_nav_reporting: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StressMatrixRow {
    pub scope_label: String,
    pub reporting_currency: String,
    pub starting_nav: f64,
    pub remaining_liquid_worst: f64,
    pub worst_pnl_pct: f64,
    pub cells: Vec<StressMatrixCell>,
}

pub async fn compute_stress_comparison_matrix(
    state: &AppState,
    selectors: &[UnifiedPortfolioSelector],
) -> std::result::Result<Vec<StressMatrixRow>, ApiError> {
    let mut rows = Vec::with_capacity(selectors.len());
    for sel in selectors.iter().take(12) {
        let (resolved, val) = evaluate_selector_mtm(state, sel, HashMap::new()).await?;
        let Ok(book) = risk_portfolio_from_valuation(&val, resolved.benchmark) else {
            continue;
        };
        let pack = compute_stress_pack(&state.deps, &book, None)
            .await
            .map_err(map_free_engine_error)?;
        let liquid = val.liquidity.immediate_cash
            + val.liquidity.cash_equivalents
            + val.liquidity.liquid_investments;
        let mut worst_pct = 0.0_f64;
        let cells: Vec<StressMatrixCell> = pack
            .scenarios
            .into_iter()
            .map(|sc| {
                if sc.total_pnl < worst_pct {
                    worst_pct = sc.total_pnl;
                }
                let pnl_rep = val.nav * sc.total_pnl;
                StressMatrixCell {
                    scenario_key: sc.key,
                    scenario_name: sc.name,
                    pnl_pct: sc.total_pnl,
                    pnl_reporting: pnl_rep,
                    stressed_nav_reporting: (val.nav + pnl_rep).max(0.0),
                }
            })
            .collect();
        rows.push(StressMatrixRow {
            scope_label: val.scope_label,
            reporting_currency: val.reporting_currency,
            starting_nav: val.nav,
            remaining_liquid_worst: (liquid + val.nav * worst_pct).max(0.0),
            worst_pnl_pct: worst_pct,
            cells,
        });
    }
    Ok(rows)
}

// ============================================================================
// Executable-Share Household Optimization & Drift (Phase 11)
// ============================================================================

/// Run optimization with full household constraints + exact executable share counts
/// (current shares -> target shares -> shares to buy/sell + residual cash + post-rounding vol/stress).
pub async fn run_wealth_optimization(
    state: &AppState,
    req: &PortfolioOptimizeRequest,
    progress: &dyn nami_core::traits::ProgressSink,
) -> std::result::Result<PortfolioOptimizeResponse, ApiError> {
    let parsed_as_of = match req.as_of_date.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map_err(|_| ApiError::unprocessable("as_of_date must be YYYY-MM-DD."))?,
        ),
        _ => None,
    };
    let selector = UnifiedPortfolioSelector {
        portfolio_id: req.saved_portfolio_id.clone(),
        group_id: req.group_id.clone(),
        portfolio_key: req.portfolio_key.clone(),
        portfolio_holdings: req.portfolio_holdings.clone(),
        portfolio_name: req.portfolio_name.clone(),
        reporting_currency: req.reporting_currency.clone(),
        as_of_date: parsed_as_of,
        include_proxies: true,
        privacy_mode: false,
        ..Default::default()
    };

    let (resolved, val) = evaluate_selector_mtm(state, &selector, HashMap::new()).await?;
    let risk_book =
        risk_portfolio_from_valuation(&val, req.benchmark.clone().or(resolved.benchmark))?;
    let nav_reporting = req
        .portfolio_nav
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(val.nav);

    let hc: HouseholdOptimizerConstraints = req.household_constraints.clone().unwrap_or_default();
    let rounding_mode = req.share_rounding_mode.unwrap_or(hc.share_rounding_mode);

    // Compile Household constraints into locked tickers + linear GroupWeightBounds!
    let mut locked_tickers = req.locked_tickers.clone();
    let mut extra_group_bounds: Vec<GroupWeightBound> = Vec::new();
    let mut household_notes: Vec<String> = Vec::new();
    let mut binding_by_ticker: HashMap<String, Vec<String>> = HashMap::new();

    // Preserve wrappers (e.g., NISA, Retirement) -> lock tickers held inside those wrappers!
    let preserve_lower: Vec<String> = hc
        .preserve_wrappers
        .iter()
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if !preserve_lower.is_empty() {
        for pos in &val.positions {
            let matches_wrapper = pos
                .tax_wrapper
                .as_deref()
                .is_some_and(|w| preserve_lower.contains(&w.trim().to_ascii_lowercase()))
                || pos
                    .tags
                    .iter()
                    .any(|t| preserve_lower.contains(&t.trim().to_ascii_lowercase()));
            if matches_wrapper {
                let tk = pos.ticker.to_ascii_uppercase();
                if !locked_tickers.iter().any(|x| x.eq_ignore_ascii_case(&tk)) {
                    locked_tickers.push(tk.clone());
                }
                binding_by_ticker.entry(tk).or_default().push(format!(
                    "Wrapper preserved ({})",
                    pos.tax_wrapper.as_deref().unwrap_or("Protected")
                ));
            }
        }
        household_notes.push(format!(
            "Preserved wrappers ({}) locked against sells.",
            hc.preserve_wrappers.join(", ")
        ));
    }

    // Optimize only specific tags -> lock every holding that does NOT carry any of those tags!
    if !hc.optimize_only_tags.is_empty() {
        let allowed_low: Vec<String> = hc
            .optimize_only_tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .collect();
        for pos in &val.positions {
            let in_scope = pos.tags.iter().any(|t| {
                let low = t.trim().to_ascii_lowercase();
                allowed_low.contains(&low)
                    || low
                        .split_once(':')
                        .is_some_and(|(_, v)| allowed_low.contains(&v.trim().to_string()))
            });
            if !in_scope {
                let tk = pos.ticker.to_ascii_uppercase();
                if !locked_tickers.iter().any(|x| x.eq_ignore_ascii_case(&tk)) {
                    locked_tickers.push(tk.clone());
                }
                binding_by_ticker
                    .entry(tk)
                    .or_default()
                    .push("Outside optimize_only_tags scope".to_string());
            }
        }
        household_notes.push(format!(
            "Restricted active trades to tags: {}.",
            hc.optimize_only_tags.join(", ")
        ));
    }

    // Overlapping tag bounds -> linear GroupWeightBounds without double-counting NAV!
    for (tag_name, (mn, mx)) in &hc.tag_bounds {
        let low = tag_name.trim().to_ascii_lowercase();
        let mut tks: Vec<String> = Vec::new();
        for pos in &val.positions {
            let hit = pos.tags.iter().any(|t| {
                let tl = t.trim().to_ascii_lowercase();
                tl == low || tl.split_once(':').is_some_and(|(_, v)| v.trim() == low)
            });
            if hit {
                let tk = pos.ticker.to_ascii_uppercase();
                if !tks.contains(&tk) {
                    tks.push(tk);
                }
            }
        }
        if !tks.is_empty() {
            extra_group_bounds.push(GroupWeightBound {
                label: format!("Tag: {tag_name}"),
                tickers: tks,
                min_weight: *mn,
                max_weight: *mx,
            });
        }
    }

    // Sector, AssetClass, Currency bounds
    for (sec, (mn, mx)) in &hc.sector_bounds {
        let tks: Vec<String> = val
            .positions
            .iter()
            .filter(|p| {
                p.sector
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(sec))
            })
            .map(|p| p.ticker.to_ascii_uppercase())
            .collect();
        if !tks.is_empty() {
            extra_group_bounds.push(GroupWeightBound {
                label: format!("Sector: {sec}"),
                tickers: tks,
                min_weight: *mn,
                max_weight: *mx,
            });
        }
    }
    for (ccy, (mn, mx)) in &hc.currency_bounds {
        let tks: Vec<String> = val
            .positions
            .iter()
            .filter(|p| p.original_currency.eq_ignore_ascii_case(ccy))
            .map(|p| p.ticker.to_ascii_uppercase())
            .collect();
        if !tks.is_empty() {
            extra_group_bounds.push(GroupWeightBound {
                label: format!("Currency: {ccy}"),
                tickers: tks,
                min_weight: *mn,
                max_weight: *mx,
            });
        }
    }
    for (ac, (mn, mx)) in &hc.asset_class_bounds {
        let low = ac.trim().to_ascii_lowercase();
        let tks: Vec<String> = val
            .positions
            .iter()
            .filter(|p| format!("{:?}", p.asset_class).to_ascii_lowercase() == low)
            .map(|p| p.ticker.to_ascii_uppercase())
            .collect();
        if !tks.is_empty() {
            extra_group_bounds.push(GroupWeightBound {
                label: format!("Asset class: {ac}"),
                tickers: tks,
                min_weight: *mn,
                max_weight: *mx,
            });
        }
    }

    if hc.owner_isolation {
        // Group positions by owner and enforce owner capital preservation (no cross-owner transfers).
        let mut by_owner: IndexMap<String, (Vec<String>, f64)> = IndexMap::new();
        for pos in &val.positions {
            let owner = pos
                .owner_label
                .clone()
                .unwrap_or_else(|| "Unassigned".to_string());
            let e = by_owner.entry(owner).or_insert_with(|| (Vec::new(), 0.0));
            let tk = pos.ticker.to_ascii_uppercase();
            if !e.0.contains(&tk) {
                e.0.push(tk);
            }
            e.1 += pos.weight_nav.unwrap_or(0.0);
        }
        if by_owner.len() > 1 {
            for (owner, (tks, w_sum)) in by_owner {
                extra_group_bounds.push(GroupWeightBound {
                    label: format!("Owner capital ({owner})"),
                    tickers: tks,
                    min_weight: Some((w_sum - 0.005).max(0.0)),
                    max_weight: Some((w_sum + 0.005).min(1.0)),
                });
            }
            household_notes.push(
                "Owner isolation active: total capital per owner is preserved so no cross-owner transfers are proposed.".to_string(),
            );
        }
    }

    // Build live executable quotes map from valued positions + fetch fresh prices for candidate tickers!
    let mut quotes: IndexMap<String, ExecutablePositionQuote> = IndexMap::new();
    for pos in &val.positions {
        let tk = pos.ticker.to_ascii_uppercase();
        let entry = quotes
            .entry(tk.clone())
            .or_insert_with(|| ExecutablePositionQuote {
                ticker: tk.clone(),
                instrument_name: pos.instrument_name.clone(),
                currency: pos.original_currency.clone(),
                mark_price_local: pos.current_price_local,
                fx_rate_to_reporting: pos.fx_rate_to_reporting,
                unit_multiplier: pos.unit_multiplier,
                current_shares: Some(0.0),
                current_mtm_reporting: Some(0.0),
                account_scope: pos.account.clone(),
                binding_constraints: binding_by_ticker.get(&tk).cloned().unwrap_or_default(),
            });
        entry.current_shares = Some(entry.current_shares.unwrap_or(0.0) + pos.quantity);
        entry.current_mtm_reporting = Some(
            entry.current_mtm_reporting.unwrap_or(0.0) + pos.reporting_market_value.unwrap_or(0.0),
        );
    }

    // Fetch live prices for candidate tickers not already in `quotes` so hedge buys show EXACT share counts!
    let missing_cands: Vec<String> = req
        .candidate_tickers
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != CASH_TICKER && !quotes.contains_key(s))
        .collect();
    if !missing_cands.is_empty() {
        let as_of = resolved.as_of_date.unwrap_or_else(latest_market_date);
        let start = as_of - chrono::Duration::days(14);
        let end = as_of + chrono::Duration::days(1);
        if let Ok(mat) = state
            .deps
            .market
            .fetch_daily_prices(&missing_cands, Some(start), Some(end), None, false)
            .await
        {
            let usd_to_rep = val.fx_rates_to_reporting.get("USD").copied().unwrap_or(1.0);
            for tk in &missing_cands {
                if let Some(vals) = mat.col_values(tk) {
                    if let Some(px) = vals.into_iter().rev().find(|v| v.is_finite() && *v > 0.0) {
                        let ccy = nami_data::fx::major_currency(tk);
                        let fx = val
                            .fx_rates_to_reporting
                            .get(ccy)
                            .copied()
                            .unwrap_or(if ccy == "USD" { usd_to_rep } else { 1.0 });
                        quotes.insert(
                            tk.clone(),
                            ExecutablePositionQuote {
                                ticker: tk.clone(),
                                instrument_name: tk.clone(),
                                currency: ccy.to_string(),
                                mark_price_local: Some(px),
                                fx_rate_to_reporting: Some(fx),
                                unit_multiplier: 1.0,
                                current_shares: Some(0.0),
                                current_mtm_reporting: Some(0.0),
                                account_scope: None,
                                binding_constraints: Vec::new(),
                            },
                        );
                    }
                }
            }
        }
    }

    let usd_to_rep = val.fx_rates_to_reporting.get("USD").copied().unwrap_or(1.0);
    let min_trade_rep = hc.min_trade_amount_usd.unwrap_or(25.0) * usd_to_rep;

    let exec_input = ExecutablePlanInput {
        reporting_currency: val.reporting_currency.clone(),
        current_nav_reporting: nav_reporting,
        rounding_mode,
        min_trade_amount_reporting: min_trade_rep,
        quotes,
        household_notes,
    };

    let engine_req = OptimizePortfolioEngineRequest {
        portfolio: risk_book,
        portfolio_key: req
            .group_id
            .as_ref()
            .map(|g| format!("group:{g}"))
            .or_else(|| {
                req.saved_portfolio_id
                    .as_ref()
                    .map(|p| format!("saved:{p}"))
            })
            .or_else(|| req.portfolio_key.clone())
            .unwrap_or_else(|| "custom".to_string()),
        benchmark: req.benchmark.clone(),
        portfolio_nav: Some(nav_reporting),
        as_of_date: parsed_as_of,
        goal: req.goal,
        book_mode: req.book_mode,
        candidate_tickers: req.candidate_tickers.clone(),
        max_weight: req.max_weight,
        min_weight: req.min_weight,
        max_gross_exposure: req.max_gross_exposure,
        max_turnover: req.max_turnover,
        min_position_weight: req.min_position_weight,
        transaction_cost_bps: req.transaction_cost_bps,
        risk_aversion: req.risk_aversion,
        factor_bounds: req.factor_bounds.clone(),
        ticker_bounds: req.ticker_bounds.clone(),
        locked_tickers,
        excluded_tickers: req.excluded_tickers.clone(),
        max_stress_loss: req.max_stress_loss,
        stress_scenario_keys: req.stress_scenario_keys.clone(),
        custom_stress_shocks: req.custom_stress_shocks.clone(),
        views: req.views.clone(),
        include_frontier: req.include_frontier,
    };

    optimize_portfolio_extended(
        &state.deps,
        &engine_req,
        &extra_group_bounds,
        Some(exec_input),
        progress,
    )
    .await
    .map_err(map_free_engine_error)
}

pub async fn compute_saved_optimization_drift(
    state: &AppState,
    optimization_id: &str,
    rounding_mode: ShareRoundingMode,
) -> std::result::Result<AllocationDriftResponse, ApiError> {
    let saved = state
        .store
        .get_optimization(optimization_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved optimization '{optimization_id}' not found."))
        })?;
    let selector = UnifiedPortfolioSelector {
        portfolio_id: saved.portfolio_id.clone(),
        group_id: saved.group_id.clone(),
        reporting_currency: Some(saved.reporting_currency.clone()),
        include_proxies: true,
        ..Default::default()
    };
    let (_, val) = evaluate_selector_mtm(state, &selector, HashMap::new()).await?;
    let mut prices_rep = IndexMap::new();
    for pos in &val.positions {
        if let (Some(px), Some(fx)) = (pos.current_price_local, pos.fx_rate_to_reporting) {
            if px > 0.0 && fx > 0.0 {
                let unit_m = if pos.unit_multiplier > 0.0 {
                    pos.unit_multiplier
                } else {
                    1.0
                };
                prices_rep.insert(pos.ticker.to_ascii_uppercase(), (px / unit_m) * fx);
            }
        }
    }
    Ok(compute_allocation_drift(
        &saved.id,
        &saved.name,
        &val.reporting_currency,
        &saved.target_weights,
        &val.risk_weights,
        Some(val.nav),
        &prices_rep,
        rounding_mode,
    ))
}

// ============================================================================
// What-If Simulation Workspace (Phase 12)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhatIfSimulationResponse {
    pub scope_label: String,
    pub reporting_currency: String,
    pub before: PortfolioValuationResponse,
    pub after: PortfolioValuationResponse,
    pub nav_delta: f64,
    pub cash_delta: f64,
    pub risk_before_vol: Option<f64>,
    pub risk_after_vol: Option<f64>,
    pub worst_stress_before: Option<f64>,
    pub worst_stress_after: Option<f64>,
    pub applied_actions: usize,
}

pub async fn simulate_what_if_actions(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    actions: &[WhatIfAction],
) -> std::result::Result<WhatIfSimulationResponse, ApiError> {
    let (resolved, before) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let mut sim_items = resolved.items.clone();
    let mut manual_fx: HashMap<String, f64> = HashMap::new();

    // Base USD/reporting FX rate from `before`
    let usd_to_rep = before
        .fx_rates_to_reporting
        .get("USD")
        .copied()
        .unwrap_or(1.0);

    for action in actions {
        match action {
            WhatIfAction::BuyShares {
                ticker,
                shares,
                price_local,
                currency,
            } => {
                let up = ticker.trim().to_ascii_uppercase();
                let qty = shares.abs();
                if let Some(existing) = sim_items
                    .iter_mut()
                    .find(|c| c.position.ticker.eq_ignore_ascii_case(&up))
                {
                    existing.position.quantity += qty;
                    if let Some(px) = price_local {
                        existing.position.manual_price = Some(*px);
                        existing.position.valuation_method = ValuationMethod::ManualPrice;
                    }
                } else {
                    let ccy = currency
                        .clone()
                        .unwrap_or_else(|| nami_data::fx::major_currency(&up).to_string());
                    let mut p = PositionRecord::from_legacy_entry(
                        "what_if",
                        &up,
                        qty,
                        PortfolioHoldingsMode::Shares,
                        None,
                        Some("Simulated"),
                        Utc::now(),
                    );
                    p.currency = ccy;
                    if let Some(px) = price_local {
                        p.manual_price = Some(*px);
                        p.valuation_method = ValuationMethod::ManualPrice;
                    }
                    sim_items.push(PositionContext {
                        portfolio_id: "what_if".to_string(),
                        portfolio_name: "Simulated".to_string(),
                        portfolio_tags: vec!["what-if".to_string()],
                        position: p,
                    });
                }
            }
            WhatIfAction::SellShares { ticker, shares, .. } => {
                let up = ticker.trim().to_ascii_uppercase();
                let mut rem = shares.abs();
                for ctx in &mut sim_items {
                    if ctx.position.ticker.eq_ignore_ascii_case(&up) && rem > 0.0 {
                        let take = rem.min(ctx.position.quantity.max(0.0));
                        ctx.position.quantity = (ctx.position.quantity - take).max(0.0);
                        rem -= take;
                    }
                }
                sim_items.retain(|c| c.position.quantity.abs() > 1e-12);
            }
            WhatIfAction::Cashflow {
                amount_reporting,
                currency,
            } => {
                let ccy = currency
                    .as_deref()
                    .unwrap_or(&before.reporting_currency)
                    .to_ascii_uppercase();
                let rate = before
                    .fx_rates_to_reporting
                    .get(&ccy)
                    .copied()
                    .unwrap_or(1.0);
                let local_amt = if rate > 0.0 {
                    *amount_reporting / rate
                } else {
                    *amount_reporting
                };
                if let Some(cash_ctx) = sim_items.iter_mut().find(|c| {
                    c.position.asset_class == AssetClass::Cash
                        && c.position.currency.eq_ignore_ascii_case(&ccy)
                }) {
                    cash_ctx.position.quantity += local_amt;
                } else {
                    let mut p = PositionRecord::from_legacy_entry(
                        "what_if",
                        &format!("CASH:{ccy}"),
                        local_amt,
                        PortfolioHoldingsMode::Shares,
                        None,
                        Some("Simulated Cash"),
                        Utc::now(),
                    );
                    p.currency = ccy;
                    p.asset_class = AssetClass::Cash;
                    p.input_mode = PositionInputMode::MonetaryBalance;
                    p.valuation_method = ValuationMethod::CashPar;
                    sim_items.push(PositionContext {
                        portfolio_id: "what_if".to_string(),
                        portfolio_name: "Simulated".to_string(),
                        portfolio_tags: vec!["what-if".to_string()],
                        position: p,
                    });
                }
            }
            WhatIfAction::FxOverride {
                currency,
                rate_to_reporting,
            } => {
                if rate_to_reporting.is_finite() && *rate_to_reporting > 0.0 && usd_to_rep > 0.0 {
                    // Convert target `rate_to_reporting` into `usd_per_unit`
                    manual_fx.insert(
                        currency.trim().to_ascii_uppercase(),
                        *rate_to_reporting / usd_to_rep,
                    );
                }
            }
            WhatIfAction::PriceShock { ticker, pct_change } => {
                let up = ticker.trim().to_ascii_uppercase();
                for ctx in &mut sim_items {
                    if ctx.position.ticker.eq_ignore_ascii_case(&up) {
                        if let Some(vp) = before
                            .positions
                            .iter()
                            .find(|p| p.position_id == ctx.position.position_id)
                        {
                            if let Some(px) = vp.current_price_local {
                                ctx.position.manual_price =
                                    Some((px * (1.0 + pct_change)).max(0.0));
                                ctx.position.valuation_method = ValuationMethod::ManualPrice;
                            } else if let Some(mv) = vp.local_market_value {
                                ctx.position.manual_market_value =
                                    Some((mv * (1.0 + pct_change)).max(0.0));
                                ctx.position.valuation_method = ValuationMethod::ManualTotal;
                            }
                        }
                    }
                }
            }
            WhatIfAction::SetWeight { ticker, weight } => {
                let up = ticker.trim().to_ascii_uppercase();
                let target_mv_rep = before.nav * weight;
                if let Some(ctx) = sim_items
                    .iter_mut()
                    .find(|c| c.position.ticker.eq_ignore_ascii_case(&up))
                {
                    if let Some(vp) = before
                        .positions
                        .iter()
                        .find(|p| p.position_id == ctx.position.position_id)
                    {
                        if let (Some(px), Some(fx)) =
                            (vp.current_price_local, vp.fx_rate_to_reporting)
                        {
                            if px > 0.0 && fx > 0.0 {
                                let unit_m = if vp.unit_multiplier > 0.0 {
                                    vp.unit_multiplier
                                } else {
                                    1.0
                                };
                                ctx.position.quantity = target_mv_rep / ((px / unit_m) * fx);
                            }
                        }
                    }
                }
            }
            WhatIfAction::RebalanceToTarget { target_weights } => {
                for (tk, &tw) in target_weights {
                    let target_mv_rep = before.nav * tw;
                    if let Some(ctx) = sim_items
                        .iter_mut()
                        .find(|c| c.position.ticker.eq_ignore_ascii_case(tk))
                    {
                        if let Some(vp) = before
                            .positions
                            .iter()
                            .find(|p| p.position_id == ctx.position.position_id)
                        {
                            if let (Some(px), Some(fx)) =
                                (vp.current_price_local, vp.fx_rate_to_reporting)
                            {
                                if px > 0.0 && fx > 0.0 {
                                    let unit_m = if vp.unit_multiplier > 0.0 {
                                        vp.unit_multiplier
                                    } else {
                                        1.0
                                    };
                                    ctx.position.quantity = target_mv_rep / ((px / unit_m) * fx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let custom_instruments = state
        .store
        .list_instruments()
        .await
        .map_err(map_store_error)?;
    let opts = MtmOptions {
        reporting_currency: before.reporting_currency.clone(),
        as_of_date: resolved.as_of_date.unwrap_or_else(latest_market_date),
        scope_label: format!("{} (What-If)", before.scope_label),
        scope_kind: "what_if".to_string(),
        include_proxies: resolved.include_proxies,
        hypothetical_nav_reporting: resolved.hypothetical_nav_reporting,
        manual_fx_usd_per_unit: manual_fx,
    };
    let after = evaluate_positions_mtm(
        &sim_items,
        &custom_instruments,
        &[],
        state.deps.market.as_ref(),
        &opts,
    )
    .await
    .map_err(map_free_engine_error)?;

    // Optional fast risk & stress before/after comparison when risk-modeled holdings exist.
    let (risk_before_vol, worst_stress_before) =
        if let Ok(b_book) = risk_portfolio_from_valuation(&before, resolved.benchmark.clone()) {
            let r = compute_book_risk_analytics(
                &state.deps,
                &b_book,
                &before.reporting_currency,
                resolved.as_of_date,
                Some(&before),
                4.0,
            )
            .await
            .ok();
            let sp = compute_stress_pack(&state.deps, &b_book, None).await.ok();
            (
                r.map(|x| x.annualized_vol),
                sp.and_then(|p| {
                    p.scenarios
                        .iter()
                        .map(|s| s.total_pnl)
                        .min_by(|a, b| a.total_cmp(b))
                }),
            )
        } else {
            (None, None)
        };
    let (risk_after_vol, worst_stress_after) =
        if let Ok(a_book) = risk_portfolio_from_valuation(&after, resolved.benchmark) {
            let r = compute_book_risk_analytics(
                &state.deps,
                &a_book,
                &after.reporting_currency,
                resolved.as_of_date,
                Some(&after),
                4.0,
            )
            .await
            .ok();
            let sp = compute_stress_pack(&state.deps, &a_book, None).await.ok();
            (
                r.map(|x| x.annualized_vol),
                sp.and_then(|p| {
                    p.scenarios
                        .iter()
                        .map(|s| s.total_pnl)
                        .min_by(|a, b| a.total_cmp(b))
                }),
            )
        } else {
            (None, None)
        };

    Ok(WhatIfSimulationResponse {
        scope_label: before.scope_label.clone(),
        reporting_currency: before.reporting_currency.clone(),
        nav_delta: after.nav - before.nav,
        cash_delta: after.cash_balance - before.cash_balance,
        before,
        after,
        risk_before_vol,
        risk_after_vol,
        worst_stress_before,
        worst_stress_after,
        applied_actions: actions.len(),
    })
}

// ============================================================================
// Data Sync & Reconciliation (Phase 13)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileRequestInput {
    pub portfolio_id: String,
    #[serde(default)]
    pub provider: SyncProviderKind,
    #[serde(default)]
    pub raw_text: Option<String>,
    #[serde(default)]
    pub candidates: Vec<ImportedPositionCandidate>,
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
    #[serde(default)]
    pub mark_missing_removed: bool,
}

fn default_dry_run() -> bool {
    true
}

pub async fn run_portfolio_reconciliation(
    state: &AppState,
    input: &ReconcileRequestInput,
    ctx: Option<&RequestContext>,
) -> std::result::Result<ReconciliationReport, ApiError> {
    let mut rec = state
        .store
        .get_portfolio(&input.portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Saved portfolio '{}' not found.",
                input.portfolio_id
            ))
        })?;

    let mut candidates = input.candidates.clone();
    if let Some(ref raw) = input.raw_text {
        if !raw.trim().is_empty() {
            let default_ccy = rec.reporting_currency.as_deref().unwrap_or("USD");
            let (parsed, _parse_warns) = parse_delimited_import(
                raw,
                input.provider,
                default_ccy,
                rec.account.as_deref().or(Some(rec.name.as_str())),
            );
            candidates.extend(parsed);
        }
    }
    if candidates.is_empty() {
        return Err(ApiError::bad_request(
            "Provide either non-empty raw_text (CSV/TSV) or structured candidates for reconciliation.",
        ));
    }

    let existing_positions = effective_positions_for_portfolio(&rec);
    let report = reconcile_positions(
        &rec.id,
        &rec.name,
        &existing_positions,
        &candidates,
        input.provider,
        input.mark_missing_removed,
        input.dry_run,
    );

    if !input.dry_run {
        rec.positions = report.proposed_positions.clone();
        sync_legacy_maps_from_positions(&mut rec);
        rec.updated_at = Some(Utc::now());
        state
            .store
            .update_portfolio(&rec.id, &rec)
            .await
            .map_err(map_store_error)?;
        state
            .audit(
                "portfolio.reconcile.apply",
                "portfolio",
                Some(rec.id.clone()),
                ctx,
            )
            .await;
    }

    Ok(report)
}

// ============================================================================
// Household Balance Sheet & Investment Report (Phases 7, 14, 15)
// ============================================================================

pub async fn generate_household_report(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    include_risk: bool,
    include_stress: bool,
) -> std::result::Result<Value, ApiError> {
    let (resolved, val) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let perf = compute_selector_performance(state, selector).await.ok();
    let risk = if include_risk {
        if let Ok(book) = risk_portfolio_from_valuation(&val, resolved.benchmark.clone()) {
            compute_book_risk_analytics(
                &state.deps,
                &book,
                &val.reporting_currency,
                resolved.as_of_date,
                Some(&val),
                4.0,
            )
            .await
            .ok()
        } else {
            None
        }
    } else {
        None
    };
    let stress = if include_stress {
        if let Ok(book) = risk_portfolio_from_valuation(&val, resolved.benchmark) {
            compute_stress_pack(&state.deps, &book, None).await.ok()
        } else {
            None
        }
    } else {
        None
    };

    let summary_text = format!(
        "{} ({}): NAV {:.2} {} (Assets {:.2}, Liabilities {:.2}, Cash {:.2}, Daily P&L {}, Pricing coverage {:.0}%, Risk modeled {:.0}%).",
        val.scope_label,
        val.as_of_date,
        val.nav,
        val.reporting_currency,
        val.gross_assets,
        val.total_liabilities,
        val.cash_balance,
        val.daily_pnl
            .map(|d| format!("{d:+.2} {}", val.reporting_currency))
            .unwrap_or_else(|| "n/a".to_string()),
        (val.coverage.directly_priced_weight
            + val.coverage.manually_valued_weight
            + val.coverage.cash_par_weight)
            * 100.0,
        (val.coverage.direct_modeled_weight + val.coverage.proxy_modeled_weight) * 100.0,
    );

    Ok(json!({
        "summary": summary_text,
        "valuation": val,
        "performance": perf,
        "risk": risk,
        "stress_pack": stress,
        "generated_at": Utc::now(),
        "model_version": nami_core::REGRESSION_ESTIMATOR_ID,
    }))
}

/// Ensure default standard tag categories exist as suggestions (non-mutating helper).
pub fn standard_tag_categories() -> Vec<TagCategory> {
    vec![
        TagCategory::Owner,
        TagCategory::Account,
        TagCategory::Geography,
        TagCategory::TaxTreatment,
        TagCategory::Theme,
        TagCategory::Strategy,
        TagCategory::Liquidity,
        TagCategory::Risk,
        TagCategory::Custom,
    ]
}

/// Quick helper to convert a monetary amount using live display FX rates (used for Horizons / Optimize MTM).
pub fn convert_currency_amount(
    amount: f64,
    from_ccy: &str,
    to_ccy: &str,
    usd_per_unit: &HashMap<String, f64>,
) -> Option<f64> {
    let rate = cross_fx_rate(from_ccy, to_ccy, usd_per_unit)?;
    Some(amount * rate)
}

/// Quick helper to run a zero-LLM optimization with NoopProgress (used by MCP & HTTP).
pub async fn run_wealth_optimization_sync(
    state: &AppState,
    req: &PortfolioOptimizeRequest,
) -> std::result::Result<PortfolioOptimizeResponse, ApiError> {
    run_wealth_optimization(state, req, &NoopProgress).await
}
