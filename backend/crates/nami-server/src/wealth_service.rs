//! Unified admin wealth-management service shared identically by HTTP routes (`/api/*`)
//! and the embedded OAuth 2.1 Streamable HTTP MCP server (`/mcp`).
//!
//! Architectural guarantee: neither the web frontend nor MCP ever implements parallel
//! financial math, valuation, aggregation, tag filtering, optimization, or reconciliation
//! logic. Both call these canonical functions over the same persistence store and engines.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{NaiveDate, Utc};
use futures_util::future::try_join_all;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nami_core::calendar::{
    latest_market_date, resolve_effective_market_date, validate_market_date,
};
use nami_core::instruments::builtin_instruments;
use nami_core::portfolio::{sample_portfolios, Portfolio, CASH_TICKER};
use nami_core::schemas::{
    PortfolioHoldingsMode, PortfolioOptimizeRequest, PortfolioOptimizeResponse,
    PortfolioSnapshotRecord, SavedPortfolioRecord,
};
use nami_core::traits::NoopProgress;
use nami_core::wealth::{
    detect_legacy_fx_cash_workaround, effective_positions_for_portfolio, eval_tag_filter,
    resolve_static_group_portfolio_ids, validate_no_group_cycle, AggregationConflict,
    AllocationDriftResponse, AssetClass, GroupSnapshotRecord, HouseholdMigrationBackup,
    HouseholdMigrationChange, HouseholdMigrationReport, HouseholdOptimizerConstraints,
    ImportedPositionCandidate, InstrumentRecord, LegacyReclassificationProposal,
    PerformanceAnalyticsResponse, PortfolioGroupKind, PortfolioGroupRecord, PortfolioRole,
    PortfolioValuationResponse, PositionInputMode, PositionRecord, ProxyTradeMapping,
    ReconciliationReport, ReverseStressRequest, ReverseStressResponse, RiskAnalyticsResponse,
    RiskProxyConfig, RiskProxyMode, ShareRoundingMode, SyncProviderKind, TagCategory,
    TagFilterExpr, TagOverlapMode, TagRuleRecord, TransactionRecord, UnifiedPortfolioSelector,
    ValuationMethod, WhatIfAction,
};
use nami_data::{
    cross_fx_rate, evaluate_positions_mtm, parse_delimited_import,
    reconcile_positions_with_catalog, MtmOptions, PositionContext, ReconcileOptions,
    SUPPORTED_CURRENCIES,
};
use nami_llm::{
    compute_book_reverse_stress, compute_book_risk_analytics, compute_stress_pack_as_of,
    optimize_portfolio_extended, OptimizePortfolioEngineRequest,
};
use nami_math::{
    compute_allocation_drift, compute_performance_analytics, revalidate_saved_optimization,
    AccountCashSeed, AccountLotQuote, ExecutablePlanInput, ExecutablePositionQuote,
    GroupWeightBound, PerformanceInput,
};

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, map_store_error, ApiError};
use crate::state::AppState;

/// Resolved positions + metadata from any `UnifiedPortfolioSelector`.
#[derive(Debug, Clone)]
pub struct ResolvedSelection {
    /// The request with its saved portfolio or group named by ID, however it was chosen: by name,
    /// by key or as the default. Look records up with this one, never with the request.
    pub selector: UnifiedPortfolioSelector,
    pub scope_label: String,
    pub scope_kind: String,
    pub reporting_currency: String,
    pub benchmark: Option<String>,
    pub member_portfolio_ids: Vec<String>,
    pub items: Vec<PositionContext>,
    pub hypothetical_nav_reporting: Option<f64>,
    pub include_proxies: bool,
    pub as_of_date: Option<NaiveDate>,
    pub holdings_snapshot_id: Option<String>,
    pub holdings_as_of_date: Option<String>,
    pub post_mtm_tag_filter: Option<TagFilterExpr>,
    pub valuation_unresolved: bool,
    pub aggregation_conflicts: Vec<AggregationConflict>,
    pub excluded_snapshot_balance_count: usize,
    pub excluded_snapshot_note: Option<String>,
    /// Group members that no longer exist, so the group total leaves them out.
    pub missing_member_count: usize,
    /// One line per snapshot holding restated for splits after the snapshot date.
    pub split_notes: Vec<String>,
}

fn filter_requires_mtm(expr: &TagFilterExpr) -> bool {
    match expr {
        TagFilterExpr::And { clauses } | TagFilterExpr::Or { clauses } => {
            clauses.iter().any(filter_requires_mtm)
        }
        TagFilterExpr::Not { clause } => filter_requires_mtm(clause),
        TagFilterExpr::MinMarketValue { .. }
        | TagFilterExpr::MaxMarketValue { .. }
        | TagFilterExpr::MinWeight { .. }
        | TagFilterExpr::MaxWeight { .. } => true,
        _ => false,
    }
}

fn is_target_proposal_portfolio(pf: &SavedPortfolioRecord) -> bool {
    pf.portfolio_role == PortfolioRole::TargetProposal
        || pf.tags.iter().any(|t| {
            let low = t.trim().to_ascii_lowercase();
            low == "target-proposal" || low == "optimized-target" || low == "hypothetical-proposal"
        })
}

fn is_aggregate_snapshot_portfolio(pf: &SavedPortfolioRecord) -> bool {
    matches!(
        pf.portfolio_role,
        PortfolioRole::ReferenceSnapshot | PortfolioRole::DerivedGroup
    ) || pf.tags.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        matches!(
            low.as_str(),
            "consolidated"
                | "aggregate"
                | "aggregate-snapshot"
                | "consolidated-snapshot"
                | "reference-snapshot"
        )
    }) || {
        let name = pf.name.trim().to_ascii_lowercase();
        name == "consolidated"
            || name == "consolidated snapshot"
            || name == "household snapshot"
            || name == "reference snapshot"
    }
}

fn position_match_symbol(pos: &PositionRecord) -> String {
    pos.isin
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&pos.ticker)
        .trim()
        .to_ascii_uppercase()
}

fn position_compat_identity(p: &PositionRecord) -> (String, String, String) {
    let inst = p
        .instrument_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("id:{}", s.to_ascii_lowercase()))
        .or_else(|| {
            p.isin
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("isin:{}", s.to_ascii_uppercase()))
        })
        .unwrap_or_else(|| format!("sym:{}", position_match_symbol(p)));
    let ccy = p.currency.trim().to_ascii_uppercase();
    let unit_key = format!(
        "{:?}:{}",
        p.input_mode,
        (p.unit_multiplier * 1_000_000.0).round() as i64
    );
    (inst, ccy, unit_key)
}

fn position_compat_match(a: &PositionRecord, b: &PositionRecord) -> bool {
    let (ia, ca, ua) = position_compat_identity(a);
    let (ib, cb, ub) = position_compat_identity(b);
    if ca != cb || ua != ub {
        return false;
    }
    if let (Some(da), Some(db)) = (a.manual_valuation_date, b.manual_valuation_date) {
        if da != db {
            return false;
        }
    }
    if ia == ib {
        return true;
    }
    // Only allow symbol match when at least one side lacks explicit `instrument_id`/`isin`
    // (never silently merge two positions with DIFFERENT explicit instrument IDs or ISINs!).
    if (ia.starts_with("id:") && ib.starts_with("id:"))
        || (ia.starts_with("isin:") && ib.starts_with("isin:"))
    {
        return false;
    }
    position_match_symbol(a) == position_match_symbol(b)
}

fn qty_approx_equal(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()))
}

fn position_approx_equal(a: &PositionRecord, b: &PositionRecord) -> bool {
    if !position_compat_match(a, b) {
        return false;
    }
    if !qty_approx_equal(a.quantity, b.quantity) {
        return false;
    }
    if let (Some(av), Some(bv)) = (a.manual_market_value, b.manual_market_value) {
        if (av - bv).abs() > 1e-4 * (1.0 + av.abs().max(bv.abs())) {
            return false;
        }
    }
    true
}

/// Find a subset of `candidates` whose quantities sum to `target_qty` (exact subset-sum for <= 12 lots).
fn find_exact_qty_subset(target_qty: f64, candidates: &[(usize, f64)]) -> Option<Vec<usize>> {
    if candidates.len() < 2 {
        return None;
    }
    let total: f64 = candidates.iter().map(|(_, q)| *q).sum();
    if qty_approx_equal(target_qty, total) {
        return Some(candidates.iter().map(|(i, _)| *i).collect());
    }
    if candidates.len() > 12 {
        return None;
    }
    let max_mask = 1usize << candidates.len();
    for mask in 1..max_mask {
        if mask.count_ones() < 2 {
            continue;
        }
        let mut sum = 0.0;
        let mut idxs = Vec::new();
        for (bit, &(orig_idx, q)) in candidates.iter().enumerate() {
            if (mask & (1usize << bit)) != 0 {
                sum += q;
                idxs.push(orig_idx);
            }
        }
        if qty_approx_equal(target_qty, sum) {
            return Some(idxs);
        }
    }
    None
}

/// Detect whether a candidate portfolio `cand` appears to be an untagged legacy aggregate snapshot
/// mirroring >= 2 other source portfolios in `others` (either 1-to-1 OR aggregated across source accounts).
fn detect_legacy_superset_sources<'a>(
    cand: &SavedPortfolioRecord,
    others: &[&'a SavedPortfolioRecord],
) -> Vec<&'a SavedPortfolioRecord> {
    let cand_pos = effective_positions_for_portfolio(cand);
    if cand_pos.len() < 2 {
        return Vec::new();
    }
    // Build combined source-symbol sums across all other eligible source portfolios so
    // consolidated snapshots that pool multi-account holdings (e.g. 208+107+110 = 425) are detected!
    let mut source_pos_all: Vec<(&SavedPortfolioRecord, Vec<PositionRecord>)> = Vec::new();
    for &src in others {
        if src.id == cand.id {
            continue;
        }
        let sp = effective_positions_for_portfolio(src);
        if !sp.is_empty() && cand_pos.len() > sp.len() {
            source_pos_all.push((src, sp));
        }
    }
    let mut matched_sources = Vec::new();
    for (src, src_pos) in &source_pos_all {
        let hits = src_pos
            .iter()
            .filter(|sp| {
                // Direct 1-to-1 match OR aggregated sum across source accounts matches a snapshot row.
                cand_pos.iter().any(|cp| {
                    if position_approx_equal(cp, sp) {
                        return true;
                    }
                    if !position_compat_match(cp, sp) {
                        return false;
                    }
                    let sum_other: f64 = source_pos_all
                        .iter()
                        .flat_map(|(_, ps)| ps.iter())
                        .filter(|op| position_compat_match(cp, op))
                        .map(|op| op.quantity)
                        .sum();
                    qty_approx_equal(cp.quantity, sum_other)
                })
            })
            .count();
        if hits > 0 && (hits as f64) / (src_pos.len() as f64) >= 0.8 {
            matched_sources.push(*src);
        }
    }
    if matched_sources.len() >= 2 {
        matched_sources
    } else {
        Vec::new()
    }
}

/// Returns `true` when an aggregate/reference snapshot carries explicit position-level lineage
/// (`source_portfolio_id`, `source_portfolio_ids`, `lineage_key`, or matching `position_id`)
/// covering every position that overlaps with `source_portfolios` (both 1-to-1 and aggregated),
/// so source holdings can be deduplicated deterministically while retaining unique snapshot-only balances.
fn snapshot_has_clean_explicit_lineage(
    snap: &SavedPortfolioRecord,
    source_portfolios: &[&SavedPortfolioRecord],
) -> bool {
    let snap_positions = effective_positions_for_portfolio(snap);
    if snap_positions.is_empty() {
        return false;
    }
    let source_pids: HashSet<&str> = source_portfolios.iter().map(|p| p.id.as_str()).collect();
    let mut source_pos_ids: HashSet<String> = HashSet::new();
    let mut source_lineage_keys: HashSet<String> = HashSet::new();
    let mut all_source_positions: Vec<PositionRecord> = Vec::new();
    for pf in source_portfolios {
        for p in effective_positions_for_portfolio(pf) {
            source_pos_ids.insert(p.position_id.clone());
            if let Some(ref lk) = p.lineage_key {
                if !lk.trim().is_empty() {
                    source_lineage_keys.insert(lk.trim().to_string());
                }
            }
            all_source_positions.push(p);
        }
    }

    let mut any_explicit_link = false;
    for sp in &snap_positions {
        let linked = source_pos_ids.contains(&sp.position_id)
            || sp.lineage_key.as_deref().is_some_and(|lk| {
                source_lineage_keys.contains(lk.trim()) || source_pos_ids.contains(lk.trim())
            })
            || sp
                .source_portfolio_id
                .as_deref()
                .is_some_and(|pid| source_pids.contains(pid))
            || sp
                .source_portfolio_ids
                .iter()
                .any(|pid| source_pids.contains(pid.as_str()))
            || sp
                .source_position_ids
                .iter()
                .any(|pid| source_pos_ids.contains(pid));
        if linked {
            any_explicit_link = true;
            continue;
        }
        // If an UNLINKED snapshot row duplicates either a single source holding or the cross-account
        // aggregate of source holdings, lineage is incomplete/ambiguous!
        let compat_sum: f64 = all_source_positions
            .iter()
            .filter(|src_p| position_compat_match(sp, src_p))
            .map(|src_p| src_p.quantity)
            .sum();
        if all_source_positions
            .iter()
            .any(|src_p| position_approx_equal(sp, src_p))
            || (compat_sum > 0.0 && qty_approx_equal(sp.quantity, compat_sum))
        {
            return false;
        }
    }
    any_explicit_link
}

/// Inspect unlinked positions inside an aggregate snapshot relative to source accounts.
/// Returns `Some((unique_count, optional_local_hint, unique_tickers))` whenever ANY unlinked
/// balance exists — including legacy FX-cash workarounds (`JPYUSD=X`) or `DirectMarket` tickers
/// that lack `manual_price` / `manual_market_value` so unique balances are NEVER silently dropped.
fn inspect_unique_snapshot_balances(
    snap: &SavedPortfolioRecord,
    source_portfolios: &[&SavedPortfolioRecord],
) -> Option<(usize, Option<f64>, Vec<String>)> {
    let mut source_positions: Vec<PositionRecord> = Vec::new();
    let mut source_pos_ids: HashSet<String> = HashSet::new();
    let mut source_lineage_keys: HashSet<String> = HashSet::new();
    let source_pids: HashSet<&str> = source_portfolios.iter().map(|p| p.id.as_str()).collect();
    for pf in source_portfolios {
        for p in effective_positions_for_portfolio(pf) {
            source_pos_ids.insert(p.position_id.clone());
            if let Some(ref lk) = p.lineage_key {
                source_lineage_keys.insert(lk.trim().to_string());
            }
            source_positions.push(p);
        }
    }
    let mut sum = 0.0_f64;
    let mut unique_count = 0_usize;
    let mut unique_tickers: Vec<String> = Vec::new();
    for sp in effective_positions_for_portfolio(snap) {
        let compat_cands: Vec<(usize, f64)> = source_positions
            .iter()
            .enumerate()
            .filter(|(_, src_p)| position_compat_match(&sp, src_p))
            .map(|(i, src_p)| (i, src_p.quantity))
            .collect();
        let linked = source_pos_ids.contains(&sp.position_id)
            || sp.lineage_key.as_deref().is_some_and(|lk| {
                source_lineage_keys.contains(lk.trim()) || source_pos_ids.contains(lk.trim())
            })
            || sp
                .source_portfolio_id
                .as_deref()
                .is_some_and(|pid| source_pids.contains(pid))
            || sp
                .source_portfolio_ids
                .iter()
                .any(|pid| source_pids.contains(pid.as_str()))
            || sp
                .source_position_ids
                .iter()
                .any(|pid| source_pos_ids.contains(pid))
            || source_positions
                .iter()
                .any(|src_p| position_approx_equal(&sp, src_p))
            || find_exact_qty_subset(sp.quantity, &compat_cands).is_some();
        if !linked && sp.quantity.abs() > 1e-12 {
            unique_count += 1;
            unique_tickers.push(sp.ticker.clone());
            if let Some(mv) = sp.manual_market_value {
                sum += mv;
            } else if sp.input_mode == PositionInputMode::MonetaryBalance
                || sp.asset_class.is_cash_like()
            {
                sum += sp.quantity;
            } else if let Some(prop) = detect_legacy_fx_cash_workaround(&sp, &snap.id, &snap.name) {
                sum += prop.proposed_quantity;
            } else if let Some(px) = sp.manual_price {
                sum += sp.quantity * px * sp.unit_multiplier;
            }
        }
    }
    if unique_count > 0 {
        Some((unique_count, (sum > 0.0).then_some(sum), unique_tickers))
    } else {
        None
    }
}

fn estimate_unique_snapshot_value_hint(
    snap: &SavedPortfolioRecord,
    source_portfolios: &[&SavedPortfolioRecord],
) -> Option<f64> {
    inspect_unique_snapshot_balances(snap, source_portfolios).and_then(|(_, hint, _)| hint)
}

/// Recursively collect dynamic child groups nested inside a static group while honoring exclusions.
fn collect_nested_dynamic_groups<'a>(
    group: &'a PortfolioGroupRecord,
    all_groups: &'a [PortfolioGroupRecord],
) -> Vec<(&'a PortfolioGroupRecord, HashSet<String>)> {
    let by_id: HashMap<&str, &PortfolioGroupRecord> =
        all_groups.iter().map(|g| (g.id.as_str(), g)).collect();
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(group.id.as_str());
    let root_excluded: HashSet<String> = group.excluded_portfolio_ids.iter().cloned().collect();
    let mut out = Vec::new();

    fn walk<'a>(
        gid: &'a str,
        by_id: &HashMap<&'a str, &'a PortfolioGroupRecord>,
        inherited_excluded: &HashSet<String>,
        visited: &mut HashSet<&'a str>,
        out: &mut Vec<(&'a PortfolioGroupRecord, HashSet<String>)>,
    ) {
        if !visited.insert(gid) {
            return;
        }
        let Some(&child) = by_id.get(gid) else {
            return;
        };
        if child.archived {
            return;
        }
        let mut branch_excluded = inherited_excluded.clone();
        for ex in &child.excluded_portfolio_ids {
            branch_excluded.insert(ex.clone());
        }
        if child.kind == PortfolioGroupKind::Dynamic {
            out.push((child, branch_excluded));
            return;
        }
        for nested in &child.member_group_ids {
            walk(nested.as_str(), by_id, &branch_excluded, visited, out);
        }
    }

    for gid in &group.member_group_ids {
        walk(gid.as_str(), &by_id, &root_excluded, &mut visited, &mut out);
    }
    out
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

fn ambiguous_name(
    name: &str,
    portfolios: &[&SavedPortfolioRecord],
    groups: &[&PortfolioGroupRecord],
) -> ApiError {
    let matches: Vec<String> = portfolios
        .iter()
        .map(|p| format!("'{}' (portfolio_id={})", p.name, p.id))
        .chain(
            groups
                .iter()
                .map(|g| format!("'{}' (group_id={})", g.name, g.id)),
        )
        .collect();
    ApiError::unprocessable(format!(
        "Ambiguous portfolio_name '{name}'. It fits {}. Pass the ID instead.",
        matches.join(", ")
    ))
}

/// The ID of the saved portfolio with this name, or with this part of a name if only one has it.
pub(crate) async fn find_saved_portfolio_id_by_name(
    state: &AppState,
    name: &str,
) -> std::result::Result<Option<String>, ApiError> {
    let target = name.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Ok(None);
    }
    let saved = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    let named = |p: &SavedPortfolioRecord| p.name.trim().to_ascii_lowercase();
    let fitting = |fits: &dyn Fn(&SavedPortfolioRecord) -> bool| {
        let matches: Vec<&SavedPortfolioRecord> = saved.iter().filter(|p| fits(p)).collect();
        Some(matches).filter(|m| !m.is_empty())
    };
    let matches = fitting(&|p| !p.archived && named(p) == target)
        .or_else(|| fitting(&|p| named(p) == target))
        .or_else(|| fitting(&|p| named(p).contains(&target)));
    match matches.as_deref() {
        None => Ok(None),
        Some([only]) => Ok(Some(only.id.clone())),
        Some(several) => Err(ambiguous_name(name, several, &[])),
    }
}

/// Resolve any `UnifiedPortfolioSelector` server-side into deduplicated `PositionContext` items.
pub async fn resolve_selector(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
) -> std::result::Result<ResolvedSelection, ApiError> {
    if let Some(d) = selector.as_of_date {
        validate_market_date(d, latest_market_date())
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    }

    // Validate mutually exclusive primary selectors so conflicting fields are NEVER silently dropped.
    let raw_gid = selector
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_dgid = selector
        .dynamic_group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(a), Some(b)) = (raw_gid, raw_dgid) {
        if a != b {
            return Err(ApiError::unprocessable(format!(
                "Ambiguous selector: both group_id ('{a}') and dynamic_group_id ('{b}') were provided."
            )));
        }
    }
    let group_id = raw_gid.or(raw_dgid);
    let portfolio_id = selector
        .portfolio_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let portfolio_key = selector
        .portfolio_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut primary_kinds: Vec<&'static str> = Vec::new();
    if group_id.is_some() {
        primary_kinds.push("group_id/dynamic_group_id");
    }
    if portfolio_id.is_some() {
        primary_kinds.push("portfolio_id");
    }
    if !selector.portfolio_ids.is_empty() {
        primary_kinds.push("portfolio_ids");
    }
    if selector.portfolio_holdings.is_some() {
        primary_kinds.push("portfolio_holdings");
    }
    if portfolio_key.is_some() {
        primary_kinds.push("portfolio_key");
    }
    if primary_kinds.len() > 1 {
        return Err(ApiError::unprocessable(format!(
            "Ambiguous portfolio selector: provide only one primary target (got {}).",
            primary_kinds.join(" + ")
        )));
    }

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
    let mut missing_member_count = 0_usize;
    let mut nested_dynamic_children: Vec<(&PortfolioGroupRecord, HashSet<String>)> = Vec::new();

    // 1. Dynamic or Static Portfolio Group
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
                        } else {
                            missing_member_count += 1;
                        }
                    }
                }
                nested_dynamic_children = collect_nested_dynamic_groups(group, &all_groups);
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
                        && !is_target_proposal_portfolio(pf)
                        && !is_aggregate_snapshot_portfolio(pf)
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
    } else if let Some(pid) = portfolio_id {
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
        let mut missing_ids = Vec::new();
        for pid in &selector.portfolio_ids {
            let trimmed = pid.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen_pids.insert(trimmed.to_string()) {
                if let Some(&pf) = by_pid.get(trimmed) {
                    names.push(pf.name.clone());
                    if benchmark.is_none() {
                        benchmark = pf.benchmark.clone();
                    }
                    if let Some(ref ccy) = pf.reporting_currency {
                        default_ccy = ccy.clone();
                    }
                    candidate_portfolios.push(pf);
                } else {
                    missing_ids.push(trimmed.to_string());
                }
            }
        }
        if !missing_ids.is_empty() {
            return Err(ApiError::not_found(format!(
                "Portfolio ID(s) not found: {}.",
                missing_ids.join(", ")
            )));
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
                lineage_note: None,
                units_recorded_on: None,
            })
            .collect();
        return Ok(ResolvedSelection {
            selector: selector.clone(),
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
            holdings_snapshot_id: None,
            holdings_as_of_date: None,
            post_mtm_tag_filter: None,
            valuation_unresolved: false,
            aggregation_conflicts: Vec::new(),
            excluded_snapshot_balance_count: 0,
            excluded_snapshot_note: None,
            missing_member_count: 0,
            split_notes: Vec::new(),
        });
    } else if let Some(pkey) = portfolio_key {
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
                lineage_note: None,
                units_recorded_on: None,
            })
            .collect();
        return Ok(ResolvedSelection {
            selector: selector.clone(),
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
            holdings_snapshot_id: None,
            holdings_as_of_date: None,
            post_mtm_tag_filter: None,
            valuation_unresolved: false,
            aggregation_conflicts: Vec::new(),
            excluded_snapshot_balance_count: 0,
            excluded_snapshot_note: None,
            missing_member_count: 0,
            split_notes: Vec::new(),
        });
    } else if let Some(name_query) = selector
        .portfolio_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Comes before the filters: they pick holdings within the portfolio that was named.
        let fits = |name: &str| name.trim().eq_ignore_ascii_case(name_query);
        let portfolios: Vec<&SavedPortfolioRecord> = all_portfolios
            .iter()
            .filter(|p| !p.archived && fits(&p.name))
            .collect();
        let groups: Vec<&PortfolioGroupRecord> = all_groups
            .iter()
            .filter(|g| !g.archived && fits(&g.name))
            .collect();
        let mut sub = selector.clone();
        sub.portfolio_name = None;
        match (portfolios.as_slice(), groups.as_slice()) {
            ([p], []) => sub.portfolio_id = Some(p.id.clone()),
            ([], [g]) => sub.group_id = Some(g.id.clone()),
            ([], []) => {
                return Err(ApiError::not_found(format!(
                    "No active saved portfolio or group matches name '{name_query}'."
                )))
            }
            _ => return Err(ambiguous_name(name_query, &portfolios, &groups)),
        }
        return Box::pin(resolve_selector(state, &sub)).await;
    } else if selector.tag_filter.is_some() || !selector.position_ids.is_empty() {
        scope_kind = "tag_filter".to_string();
        scope_label = "Filtered Holdings".to_string();
        for pf in &all_portfolios {
            if !pf.archived
                && !is_target_proposal_portfolio(pf)
                && !is_aggregate_snapshot_portfolio(pf)
                && seen_pids.insert(pf.id.clone())
            {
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
            if !pf.archived
                && !is_target_proposal_portfolio(pf)
                && !is_aggregate_snapshot_portfolio(pf)
                && seen_pids.insert(pf.id.clone())
            {
                candidate_portfolios.push(pf);
            }
        }
    }

    // Double-count, lineage deduplication, and mixed-mode safety guards when aggregating > 1 saved portfolio:
    let mut valuation_unresolved = false;
    let mut aggregation_conflicts: Vec<AggregationConflict> = Vec::new();
    let mut lineage_reference_snapshots: Vec<&SavedPortfolioRecord> = Vec::new();
    let mut excluded_snapshot_balance_count = 0_usize;
    let mut excluded_snapshot_notes: Vec<String> = Vec::new();

    // In `all_saved` default household view, check whether any ReferenceSnapshot / legacy aggregate
    // snapshot also exists alongside source accounts so unique snapshot-only balances (e.g. standalone
    // yen cash or legacy `JPYUSD=X` deposits) are either cleanly retained via explicit lineage or
    // disclosed as excluded & unresolved (NEVER silently omitted!).
    if scope_kind == "all_saved" && !candidate_portfolios.is_empty() {
        for pf in &all_portfolios {
            if pf.archived
                || is_target_proposal_portfolio(pf)
                || !is_aggregate_snapshot_portfolio(pf)
            {
                continue;
            }
            if snapshot_has_clean_explicit_lineage(pf, &candidate_portfolios) {
                lineage_reference_snapshots.push(pf);
            } else if let Some((uniq_cnt, hint, uniq_tickers)) =
                inspect_unique_snapshot_balances(pf, &candidate_portfolios)
            {
                valuation_unresolved = true;
                excluded_snapshot_balance_count += uniq_cnt;
                let mut pids = vec![pf.id.clone()];
                let mut pnames = vec![pf.name.clone()];
                for src in &candidate_portfolios {
                    pids.push(src.id.clone());
                    pnames.push(src.name.clone());
                }
                let ticker_summary = uniq_tickers.join(", ");
                let hint_str = hint
                    .map(|h| format!(" (~{h:.0} local units)"))
                    .unwrap_or_default();
                let note = format!(
                    "Excluded {uniq_cnt} unlinked unique balance(s) [{ticker_summary}]{hint_str} from reference snapshot '{}' ({}) to avoid double-counting source accounts; run migration preview to reconcile.",
                    pf.name, pf.id
                );
                excluded_snapshot_notes.push(note);
                aggregation_conflicts.push(AggregationConflict {
                    kind: "unlinked_snapshot_with_unique_balance".to_string(),
                    portfolio_ids: pids,
                    portfolio_names: pnames,
                    ticker: uniq_tickers.first().cloned(),
                    detail: format!(
                        "Reference snapshot '{}' ({}) overlaps source accounts without explicit position lineage AND contains {uniq_cnt} unique balance(s) [{ticker_summary}]{hint_str} not present in any source account. Excluded from naive double-counting, so headline total is UNRESOLVED and incomplete until migrated.",
                        pf.name, pf.id
                    ),
                    unique_retained_value_hint: hint,
                    recommended_action: "Run household migration preview (POST /api/wealth/migration/preview or reconcile_portfolio_data action=migration_preview) to link position lineage and preserve unique cash once.".to_string(),
                });
            }
        }
    }

    if candidate_portfolios.len() > 1 {
        let source_only: Vec<&SavedPortfolioRecord> = candidate_portfolios
            .iter()
            .copied()
            .filter(|pf| !is_aggregate_snapshot_portfolio(pf))
            .collect();
        let agg_only: Vec<&SavedPortfolioRecord> = candidate_portfolios
            .iter()
            .copied()
            .filter(|pf| is_aggregate_snapshot_portfolio(pf))
            .collect();
        if !agg_only.is_empty() && !source_only.is_empty() {
            let mut unlinked_agg: Vec<&SavedPortfolioRecord> = Vec::new();
            for snap in agg_only {
                if snapshot_has_clean_explicit_lineage(snap, &source_only) {
                    lineage_reference_snapshots.push(snap);
                } else {
                    unlinked_agg.push(snap);
                }
            }
            if !unlinked_agg.is_empty() {
                let agg_names: Vec<&str> = unlinked_agg.iter().map(|pf| pf.name.as_str()).collect();
                return Err(ApiError::unprocessable(format!(
                    "Cannot aggregate consolidated/snapshot portfolio ({}) together with source portfolios without explicit position lineage because doing so double-counts holdings. Select either the source portfolios/group or the snapshot alone, or run household migration preview to link lineage and retain unique cash once.",
                    agg_names.join(", ")
                )));
            }
            // Replace candidate_portfolios with source portfolios first; lineage_reference_snapshots
            // will contribute ONLY their unique non-source positions below.
            candidate_portfolios = source_only;
        }

        // Detect untagged legacy snapshots masquerading as regular source accounts (mirroring >= 2 other source portfolios).
        if candidate_portfolios.len() >= 3 {
            let snapshot_copy = candidate_portfolios.clone();
            let mut suspected_ids: HashSet<String> = HashSet::new();
            for &cand in &snapshot_copy {
                let matched_sources = detect_legacy_superset_sources(cand, &snapshot_copy);
                if !matched_sources.is_empty() {
                    suspected_ids.insert(cand.id.clone());
                    valuation_unresolved = true;
                    let hint = estimate_unique_snapshot_value_hint(cand, &matched_sources);
                    let mut pids = vec![cand.id.clone()];
                    let mut pnames = vec![cand.name.clone()];
                    for s in &matched_sources {
                        pids.push(s.id.clone());
                        pnames.push(s.name.clone());
                    }
                    let unique_msg = hint
                        .map(|h| format!(" It also appears to hold unique balance(s) (~{h:.0}) that must not be silently dropped."))
                        .unwrap_or_default();
                    aggregation_conflicts.push(AggregationConflict {
                        kind: "ambiguous_legacy_snapshot_overlap".to_string(),
                        portfolio_ids: pids,
                        portfolio_names: pnames,
                        ticker: None,
                        detail: format!(
                            "Untagged portfolio '{}' ({}) mirrors positions from {} other source portfolios in this selection ({}). Excluded from naive summing to prevent double counting, and headline NAV is marked UNRESOLVED until reviewed.{unique_msg}",
                            cand.name,
                            cand.id,
                            matched_sources.len(),
                            matched_sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "),
                        ),
                        unique_retained_value_hint: hint,
                        recommended_action: "Run household migration preview (POST /api/wealth/migration/preview or reconcile_portfolio_data action=migration_preview) to classify sources, link lineage, and extract unique cash cleanly.".to_string(),
                    });
                }
            }
            if !suspected_ids.is_empty() {
                candidate_portfolios.retain(|pf| !suspected_ids.contains(&pf.id));
            }
        }

        let has_weight_book = candidate_portfolios.iter().any(|pf| {
            let ps = effective_positions_for_portfolio(pf);
            !ps.is_empty() && ps.iter().all(|p| p.input_mode == PositionInputMode::Weight)
        });
        let has_unit_book = candidate_portfolios.iter().any(|pf| {
            let ps = effective_positions_for_portfolio(pf);
            ps.iter().any(|p| p.input_mode != PositionInputMode::Weight)
        });
        if has_weight_book && has_unit_book {
            return Err(ApiError::unprocessable(
                "Cannot combine hypothetical percentage-weight portfolios directly with actual share/unit portfolios in one group without converting weights to explicit share or monetary holdings.",
            ));
        }
    }

    let defer_filter_to_mtm = active_filter.as_ref().is_some_and(filter_requires_mtm);
    let pos_id_filter: HashSet<&str> = selector.position_ids.iter().map(String::as_str).collect();
    let mut items: Vec<PositionContext> = Vec::new();
    let mut member_ids: Vec<String> = Vec::new();
    let mut seen_pos_ids: HashSet<String> = HashSet::new();
    let mut seen_lineage_keys: HashSet<String> = HashSet::new();
    let mut included_source_pids: HashSet<String> = HashSet::new();
    let mut holdings_snapshot_id: Option<String> = None;
    let mut holdings_as_of_date: Option<String> = None;
    let mut split_notes: Vec<String> = Vec::new();

    for pf in &candidate_portfolios {
        let mut snapshot_units_recorded_on: Option<NaiveDate> = None;
        // Optional snapshot override: fail closed with 404 if caller explicitly requested a snapshot_id not found!
        let positions: Vec<PositionRecord> = if let Some(ref snap_id) = selector.snapshot_id {
            let snap = state
                .store
                .get_snapshot(&pf.id, snap_id)
                .await
                .map_err(map_store_error)?
                .ok_or_else(|| {
                    ApiError::not_found(format!(
                        "Portfolio snapshot '{snap_id}' not found for portfolio '{}'.",
                        pf.id
                    ))
                })?;
            holdings_snapshot_id = Some(snap.id.clone());
            holdings_as_of_date = Some(snap.as_of_date.format("%Y-%m-%d").to_string());
            snapshot_units_recorded_on = nami_data::units_recorded_on(&snap);
            let mut recorded: Vec<PositionRecord> = if !snap.positions.is_empty() {
                snap.positions
            } else if let Some(ref qtys) = snap.position_quantities {
                qtys.iter()
                    .map(|(t, &q)| {
                        PositionRecord::from_legacy_entry(
                            &pf.id,
                            t,
                            q,
                            PortfolioHoldingsMode::Shares,
                            pf.owner_label.as_deref(),
                            pf.account.as_deref().or(Some(pf.name.as_str())),
                            snap.created_at,
                        )
                    })
                    .collect()
            } else {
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
            };
            if snapshot_units_recorded_on.is_none() {
                split_notes.extend(
                    nami_data::restate_for_splits(
                        &mut recorded,
                        snap.as_of_date,
                        state.deps.market.as_ref(),
                    )
                    .await
                    .map_err(map_free_engine_error)?,
                );
            }
            recorded
        } else {
            effective_positions_for_portfolio(pf)
        };

        let mut added_any = false;
        for mut pos in positions {
            if !pos_id_filter.is_empty() && !pos_id_filter.contains(pos.position_id.as_str()) {
                continue;
            }
            // Deduplicate by stable position_id and lineage_key across portfolios/groups
            if !seen_pos_ids.insert(pos.position_id.clone()) {
                continue;
            }
            if let Some(ref lk) = pos.lineage_key {
                let lk_trim = lk.trim();
                if !lk_trim.is_empty() && !seen_lineage_keys.insert(lk_trim.to_string()) {
                    continue;
                }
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

            if !defer_filter_to_mtm {
                if let Some(ref filter) = active_filter {
                    if !eval_tag_filter(filter, &pos, &pf.id, &pf.tags, &[], None, None) {
                        continue;
                    }
                }
            }
            items.push(PositionContext {
                portfolio_id: pf.id.clone(),
                portfolio_name: pf.name.clone(),
                portfolio_tags: pf.tags.clone(),
                units_recorded_on: if selector.snapshot_id.is_some() {
                    snapshot_units_recorded_on
                } else {
                    Some(pos.updated_at.date_naive())
                },
                position: pos,
                lineage_note: None,
            });
            added_any = true;
        }
        if added_any {
            included_source_pids.insert(pf.id.clone());
            member_ids.push(pf.id.clone());
        }
    }

    // Retain unique non-source positions (e.g. standalone JPY cash) from explicitly lineage-linked
    // ReferenceSnapshots exactly once while skipping all source-linked copied holdings.
    for snap in lineage_reference_snapshots {
        let positions = effective_positions_for_portfolio(snap);
        let mut added_unique = false;
        for mut pos in positions {
            if !pos_id_filter.is_empty() && !pos_id_filter.contains(pos.position_id.as_str()) {
                continue;
            }
            if pos
                .source_portfolio_id
                .as_deref()
                .is_some_and(|spid| included_source_pids.contains(spid))
                || pos
                    .source_portfolio_ids
                    .iter()
                    .any(|spid| included_source_pids.contains(spid))
                || pos
                    .source_position_ids
                    .iter()
                    .any(|spid| seen_pos_ids.contains(spid))
            {
                continue;
            }
            if let Some(ref lk) = pos.lineage_key {
                let lk_trim = lk.trim();
                if !lk_trim.is_empty()
                    && (seen_lineage_keys.contains(lk_trim) || seen_pos_ids.contains(lk_trim))
                {
                    continue;
                }
            }
            if !seen_pos_ids.insert(pos.position_id.clone()) {
                continue;
            }
            if let Some(ref lk) = pos.lineage_key {
                let lk_trim = lk.trim();
                if !lk_trim.is_empty() {
                    seen_lineage_keys.insert(lk_trim.to_string());
                }
            }
            if pos.account.is_none() {
                pos.account = snap.account.clone().or_else(|| Some(snap.name.clone()));
            }
            if pos.brokerage.is_none() {
                pos.brokerage = snap.brokerage.clone();
            }
            if pos.owner_label.is_none() {
                pos.owner_label = snap.owner_label.clone();
            }
            if pos.tax_wrapper.is_none() {
                pos.tax_wrapper = snap.tax_wrapper.clone();
            }
            pos.tags = apply_tag_rules(&pos, &snap.id, &snap.tags, &tag_rules);
            if !defer_filter_to_mtm {
                if let Some(ref filter) = active_filter {
                    if !eval_tag_filter(filter, &pos, &snap.id, &snap.tags, &[], None, None) {
                        continue;
                    }
                }
            }
            items.push(PositionContext {
                portfolio_id: snap.id.clone(),
                portfolio_name: snap.name.clone(),
                portfolio_tags: snap.tags.clone(),
                units_recorded_on: Some(pos.updated_at.date_naive()),
                position: pos,
                lineage_note: Some(format!(
                    "Unique balance retained once from reference snapshot '{}' (source-linked holdings deduplicated by lineage).",
                    snap.name
                )),
            });
            added_unique = true;
        }
        if added_unique && !member_ids.contains(&snap.id) {
            member_ids.push(snap.id.clone());
        }
    }

    // Include positions matched by nested dynamic child groups (if any), deduplicated by position_id.
    for (dyn_child, branch_excluded) in nested_dynamic_children {
        for pf in &all_portfolios {
            if pf.archived
                || is_target_proposal_portfolio(pf)
                || is_aggregate_snapshot_portfolio(pf)
                || branch_excluded.contains(&pf.id)
            {
                continue;
            }
            let positions = effective_positions_for_portfolio(pf);
            let mut added_any = false;
            for mut pos in positions {
                if !pos_id_filter.is_empty() && !pos_id_filter.contains(pos.position_id.as_str()) {
                    continue;
                }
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
                pos.tags = apply_tag_rules(&pos, &pf.id, &pf.tags, &tag_rules);
                if let Some(ref rule) = dyn_child.dynamic_rule {
                    if !eval_tag_filter(rule, &pos, &pf.id, &pf.tags, &[], None, None) {
                        continue;
                    }
                }
                if !defer_filter_to_mtm {
                    if let Some(ref filter) = active_filter {
                        if !eval_tag_filter(filter, &pos, &pf.id, &pf.tags, &[], None, None) {
                            continue;
                        }
                    }
                }
                if !seen_pos_ids.insert(pos.position_id.clone()) {
                    continue;
                }
                items.push(PositionContext {
                    portfolio_id: pf.id.clone(),
                    portfolio_name: pf.name.clone(),
                    portfolio_tags: pf.tags.clone(),
                    units_recorded_on: Some(pos.updated_at.date_naive()),
                    position: pos,
                    lineage_note: None,
                });
                added_any = true;
            }
            if added_any && !member_ids.contains(&pf.id) {
                member_ids.push(pf.id.clone());
            }
        }
    }

    // Ambiguous cross-portfolio overlap guard: flag identical (account, ticker/isin, tax_wrapper, owner, qty)
    // across DIFFERENT source portfolios when both have an explicit shared account name.
    // Track all prior entries per key (`Vec`) so 3+ portfolio collisions are never masked.
    if member_ids.len() > 1 {
        type OverlapKey = (String, String, String, String);
        let mut seen_cross: HashMap<OverlapKey, Vec<(String, String, f64)>> = HashMap::new();
        for ctx in &items {
            let pos = &ctx.position;
            let acct = pos
                .account
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            // Only flag when an explicit account label collides across TWO different portfolios
            // (different accounts like JP-A vs SG-1 holding NVDA is legitimate overlap, NOT ambiguous!).
            if acct.is_empty() || acct == ctx.portfolio_name.trim().to_ascii_lowercase() {
                continue;
            }
            let sym = pos
                .isin
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&pos.ticker)
                .trim()
                .to_ascii_uppercase();
            let wrap = pos
                .tax_wrapper
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let owner = pos
                .owner_label
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let key = (acct.clone(), sym.clone(), wrap, owner);
            let entries = seen_cross.entry(key).or_default();
            if let Some((prev_pid, prev_pname, _prev_qty)) =
                entries.iter().find(|(prev_pid, _, prev_qty)| {
                    prev_pid != &ctx.portfolio_id && (prev_qty - pos.quantity).abs() < 1e-8
                })
            {
                return Err(ApiError::unprocessable(format!(
                    "Ambiguous duplicate holding detected before summing: {sym} (qty {:.4}) in account '{}' appears in both '{}' ({prev_pid}) and '{}' ({}). Deduplicate, assign distinct accounts/wrappers, or remove one source portfolio before aggregating.",
                    pos.quantity,
                    pos.account.as_deref().unwrap_or(&acct),
                    prev_pname,
                    ctx.portfolio_name,
                    ctx.portfolio_id,
                )));
            }
            entries.push((
                ctx.portfolio_id.clone(),
                ctx.portfolio_name.clone(),
                pos.quantity,
            ));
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
        selector: UnifiedPortfolioSelector {
            portfolio_id: portfolio_id.map(str::to_string),
            group_id: group_id.map(str::to_string),
            dynamic_group_id: None,
            ..selector.clone()
        },
        scope_label,
        scope_kind,
        reporting_currency,
        benchmark,
        member_portfolio_ids: member_ids,
        items,
        hypothetical_nav_reporting: hypothetical_nav,
        include_proxies: selector.include_proxies,
        as_of_date: selector.as_of_date,
        holdings_snapshot_id,
        holdings_as_of_date,
        post_mtm_tag_filter: if defer_filter_to_mtm {
            active_filter
        } else {
            None
        },
        valuation_unresolved,
        aggregation_conflicts,
        excluded_snapshot_balance_count,
        excluded_snapshot_note: if excluded_snapshot_notes.is_empty() {
            None
        } else {
            Some(excluded_snapshot_notes.join(" "))
        },
        missing_member_count,
        split_notes,
    })
}

/// Evaluate complete multicurrency MTM valuation for any `UnifiedPortfolioSelector`.
pub async fn evaluate_selector_mtm(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    manual_fx_usd_per_unit: HashMap<String, f64>,
) -> std::result::Result<(ResolvedSelection, PortfolioValuationResponse), ApiError> {
    evaluate_selector_mtm_with_nav(state, selector, manual_fx_usd_per_unit, None).await
}

/// Evaluate multicurrency MTM valuation with an optional declared NAV override for weights-only books.
pub async fn evaluate_selector_mtm_with_nav(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    manual_fx_usd_per_unit: HashMap<String, f64>,
    declared_hypothetical_nav: Option<f64>,
) -> std::result::Result<(ResolvedSelection, PortfolioValuationResponse), ApiError> {
    let mut resolved = resolve_selector(state, selector).await?;
    if let Some(nav_ov) = declared_hypothetical_nav.filter(|v| v.is_finite() && *v > 0.0) {
        if resolved
            .items
            .iter()
            .all(|i| i.position.input_mode == PositionInputMode::Weight)
        {
            resolved.hypothetical_nav_reporting = Some(nav_ov);
        }
    }
    let rep_ccy = resolved.reporting_currency.to_ascii_uppercase();
    if !SUPPORTED_CURRENCIES.contains(&rep_ccy.as_str())
        && !manual_fx_usd_per_unit
            .keys()
            .any(|k| k.eq_ignore_ascii_case(&rep_ccy))
    {
        return Err(ApiError::unprocessable(format!(
            "Unsupported reporting_currency '{rep_ccy}'. Supported currencies: {} (or supply manual_fx_usd_per_unit).",
            SUPPORTED_CURRENCIES.join(", ")
        )));
    }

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
        .filter(|t| member_set.contains(t.portfolio_id.as_str()))
        .collect();

    let live_as_of = latest_market_date();
    let effective_as_of = match resolved.as_of_date {
        Some(d) => resolve_effective_market_date(d, live_as_of),
        None => live_as_of,
    };
    let curated_snapshot_as_of = state
        .deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let holdings_basis = if resolved.holdings_snapshot_id.is_some() {
        Some("historical_snapshot_holdings".to_string())
    } else if resolved.as_of_date.is_some_and(|d| d < live_as_of) {
        Some("current_units_revalued_historically".to_string())
    } else {
        None
    };

    let opts = MtmOptions {
        reporting_currency: rep_ccy.clone(),
        as_of_date: effective_as_of,
        scope_label: resolved.scope_label.clone(),
        scope_kind: resolved.scope_kind.clone(),
        include_proxies: resolved.include_proxies,
        hypothetical_nav_reporting: resolved.hypothetical_nav_reporting,
        manual_fx_usd_per_unit: manual_fx_usd_per_unit.clone(),
        requested_as_of_date: resolved.as_of_date,
        holdings_basis,
        holdings_snapshot_id: resolved.holdings_snapshot_id.clone(),
        holdings_as_of_date: resolved.holdings_as_of_date.clone(),
        curated_snapshot_as_of,
        valuation_unresolved: resolved.valuation_unresolved,
        aggregation_conflicts: resolved.aggregation_conflicts.clone(),
    };

    let mut val = evaluate_positions_mtm(
        &resolved.items,
        &custom_instruments,
        &scoped_txs,
        state.deps.market.as_ref(),
        &opts,
    )
    .await
    .map_err(map_free_engine_error)?;

    disclose_left_out_balances(&resolved, &mut val);
    val.warnings.extend(resolved.split_notes.iter().cloned());

    // If the tag filter contained MTM/weight predicates (MinMarketValue/MaxMarketValue/MinWeight/MaxWeight),
    // evaluate those predicates against the real MTM valuation and recompute cleanly on the filtered slice.
    if let Some(ref post_filter) = resolved.post_mtm_tag_filter {
        let mv_by_pid: HashMap<&str, (Option<f64>, Option<f64>)> = val
            .positions
            .iter()
            .map(|p| {
                (
                    p.position_id.as_str(),
                    (p.reporting_market_value, p.weight_nav),
                )
            })
            .collect();
        resolved.items.retain(|ctx| {
            let (mv, wt) = mv_by_pid
                .get(ctx.position.position_id.as_str())
                .copied()
                .unwrap_or((None, None));
            eval_tag_filter(
                post_filter,
                &ctx.position,
                &ctx.portfolio_id,
                &ctx.portfolio_tags,
                &[],
                mv,
                wt,
            )
        });
        let mut filtered_val = evaluate_positions_mtm(
            &resolved.items,
            &custom_instruments,
            &scoped_txs,
            state.deps.market.as_ref(),
            &opts,
        )
        .await
        .map_err(map_free_engine_error)?;
        disclose_left_out_balances(&resolved, &mut filtered_val);
        filtered_val
            .warnings
            .extend(resolved.split_notes.iter().cloned());
        return Ok((resolved, filtered_val));
    }

    Ok((resolved, val))
}

/// Mark a total as incomplete, and say why, when the selection had to leave something out.
fn disclose_left_out_balances(resolved: &ResolvedSelection, val: &mut PortfolioValuationResponse) {
    val.excluded_snapshot_balance_count = resolved.excluded_snapshot_balance_count;
    val.excluded_snapshot_note = resolved.excluded_snapshot_note.clone();
    if resolved.excluded_snapshot_balance_count > 0 {
        val.data_complete = false;
        if let Some(ref note) = resolved.excluded_snapshot_note {
            if !val.warnings.contains(note) {
                val.warnings.push(note.clone());
            }
        }
    }
    if resolved.missing_member_count > 0 {
        val.data_complete = false;
        val.warnings.push(format!(
            "{} portfolio(s) in the group '{}' no longer exist and are not in this total. Update the group's members.",
            resolved.missing_member_count, resolved.scope_label
        ));
    }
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
    if val.modeled_value_reporting.is_some_and(|v| v < 0.0) {
        return Err(ApiError::bad_request(format!(
            "The modeled holdings in this selection are net short ({:.2} {}). Percentage risk and stress results need a positive net value; include the cash that backs the short positions.",
            val.modeled_capital(),
            val.reporting_currency
        )));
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

pub(crate) fn sync_legacy_maps_from_positions(record: &mut SavedPortfolioRecord) {
    if record.positions.is_empty() {
        record.holdings.clear();
        record.position_quantities = None;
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

pub(crate) fn new_position_id() -> String {
    format!("pos_{}", uuid::Uuid::new_v4().simple())
}

/// Reject an entry the performance maths would silently read as zero money.
pub(crate) fn check_transaction(tx: &TransactionRecord) -> std::result::Result<(), String> {
    use nami_core::wealth::TransactionKind as Kind;
    let numbers = [
        ("quantity", Some(tx.quantity)),
        ("price", tx.price),
        ("gross_amount", Some(tx.gross_amount)),
        ("fee", Some(tx.fee)),
        ("tax", Some(tx.tax)),
        ("fx_rate_to_usd", tx.fx_rate_to_usd),
    ];
    for (name, value) in numbers {
        if value.is_some_and(|v| !v.is_finite()) {
            return Err(format!("'{name}' must be a finite number."));
        }
    }
    if tx.portfolio_id.trim().is_empty() {
        return Err("'portfolio_id' is required.".to_string());
    }
    let no_amount = tx.gross_amount == 0.0;
    match tx.kind {
        Kind::Buy | Kind::Sell if tx.ticker.trim().is_empty() => {
            Err("A buy or sell needs 'ticker'.".to_string())
        }
        Kind::Buy | Kind::Sell if tx.quantity == 0.0 => {
            Err("A buy or sell needs 'quantity'.".to_string())
        }
        Kind::Buy | Kind::Sell if no_amount && tx.price.is_none() => Err(
            "A buy or sell needs 'price' or 'gross_amount' (send price 0 for free shares)."
                .to_string(),
        ),
        Kind::Split if tx.quantity <= 0.0 => {
            Err("A split needs its ratio in 'quantity' (2 for a 2-for-1 split).".to_string())
        }
        Kind::Deposit
        | Kind::Withdrawal
        | Kind::Dividend
        | Kind::Interest
        | Kind::Fee
        | Kind::Tax
            if no_amount =>
        {
            Err("This kind of transaction needs 'gross_amount'.".to_string())
        }
        _ => Ok(()),
    }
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
    // Consolidation counts a shared position ID once, so a copy that kept them would
    // replace the original's amounts in combined totals.
    for position in &mut copy.positions {
        position.position_id = new_position_id();
        if copy.portfolio_role == PortfolioRole::SourceAccount {
            position.lineage_key = None;
        }
    }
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

/// Adds the cash flows saved with a portfolio's snapshots, except those it also has as transactions.
fn add_snapshot_cash_flows(
    transactions: &mut Vec<TransactionRecord>,
    portfolio_id: &str,
    snapshots: &[PortfolioSnapshotRecord],
) {
    for s in snapshots {
        for (idx, cf) in s.cash_flows.iter().enumerate() {
            if !cf.amount.is_finite() || cf.amount < 0.0 {
                continue;
            }
            let tx_kind = match cf.kind.trim().to_ascii_lowercase().as_str() {
                "deposit" => nami_core::wealth::TransactionKind::Deposit,
                "withdrawal" => nami_core::wealth::TransactionKind::Withdrawal,
                "dividend" => nami_core::wealth::TransactionKind::Dividend,
                "interest" => nami_core::wealth::TransactionKind::Interest,
                "fee" => nami_core::wealth::TransactionKind::Fee,
                "tax" => nami_core::wealth::TransactionKind::Tax,
                _ => nami_core::wealth::TransactionKind::Transfer,
            };
            let cf_id = cf
                .idempotency_key
                .clone()
                .unwrap_or_else(|| format!("snapcf:{}:{idx}", s.id));
            // Both sides of a transfer between two portfolios may carry the same key.
            let already_counted = transactions.iter().any(|t| {
                t.portfolio_id == portfolio_id
                    && (t.id == cf_id
                        || (cf.idempotency_key.is_some()
                            && t.idempotency_key == cf.idempotency_key))
            });
            if !already_counted {
                transactions.push(TransactionRecord {
                    id: cf_id,
                    portfolio_id: portfolio_id.to_string(),
                    position_id: cf.position_id.clone(),
                    instrument_id: None,
                    ticker: cf
                        .ticker
                        .clone()
                        .unwrap_or_else(|| format!("CASH-{}", cf.currency.to_ascii_uppercase())),
                    kind: tx_kind,
                    trade_date: cf.date,
                    quantity: 0.0,
                    price: None,
                    gross_amount: cf.amount,
                    fee: cf.fee.unwrap_or(0.0),
                    tax: cf.tax.unwrap_or(0.0),
                    currency: cf.currency.clone(),
                    fx_rate_to_usd: cf.fx_rate_to_usd,
                    account: None,
                    notes: cf.notes.clone().unwrap_or_default(),
                    source: Some("portfolio_snapshot".to_string()),
                    idempotency_key: cf.idempotency_key.clone(),
                    created_at: s.created_at,
                });
            }
        }
    }
}

/// Adds the money paid into and out of a group's portfolios while it held them: the cash flows saved
/// with their snapshots, and the transactions of portfolios that have left the group since.
/// `members_on` names the portfolios behind each value of the group. Returns a note for each kind of
/// cash flow that could not be counted.
async fn add_group_cash_flows(
    state: &AppState,
    group_id: &str,
    current: &[PositionContext],
    members_on: &BTreeMap<NaiveDate, Vec<String>>,
    other_transactions: Vec<TransactionRecord>,
    transactions: &mut Vec<TransactionRecord>,
) -> std::result::Result<Vec<String>, ApiError> {
    let ids: BTreeSet<&str> = members_on.values().flatten().map(String::as_str).collect();
    let (portfolios, groups, snapshots) = tokio::try_join!(
        state.store.list_portfolios(),
        state.store.list_groups(),
        try_join_all(ids.iter().map(|id| state.store.list_snapshots(id))),
    )
    .map_err(map_store_error)?;

    let mut held: HashMap<&str, usize> = HashMap::new();
    for item in current {
        *held.entry(item.portfolio_id.as_str()).or_default() += 1;
    }
    let picks_by_rule = groups.iter().find(|g| g.id == group_id).is_none_or(|g| {
        g.kind == PortfolioGroupKind::Dynamic
            || !collect_nested_dynamic_groups(g, &groups).is_empty()
    });
    // A deposit into a portfolio that is only partly in the group may have gone into the other part.
    let held_in_full = |id: &str| match held.get(id) {
        Some(count) => portfolios
            .iter()
            .any(|p| p.id == id && effective_positions_for_portfolio(p).len() == *count),
        None => !picks_by_rule,
    };
    // A cash flow explains the change from one value of the group to the next, so its portfolio must
    // be behind one of the two.
    let in_group = |id: &str, day: NaiveDate| {
        let before = members_on.range(..day).next_back();
        let after = members_on.range(day..).next();
        before
            .into_iter()
            .chain(after)
            .any(|(_, members)| members.iter().any(|m| m == id))
    };

    transactions.extend(
        other_transactions
            .into_iter()
            .filter(|t| in_group(&t.portfolio_id, t.trade_date) && held_in_full(&t.portfolio_id)),
    );
    let mut left_out = 0;
    for (id, saved) in ids.iter().zip(snapshots) {
        let mut saved = PortfolioSnapshotRecord::in_effect(saved);
        for snapshot in &mut saved {
            snapshot.cash_flows.retain(|flow| in_group(id, flow.date));
        }
        let counted = transactions.len();
        add_snapshot_cash_flows(transactions, id, &saved);
        if !held_in_full(id) {
            left_out += transactions.len() - counted;
            transactions.truncate(counted);
        }
    }

    let mut notes = Vec::new();
    if left_out > 0 {
        notes.push(format!(
            "Excluded {left_out} cash flow(s) saved with snapshots of portfolios whose holdings are not all in this group, because the money may have gone into the other holdings."
        ));
    }
    let deleted = ids
        .iter()
        .filter(|id| !portfolios.iter().any(|p| p.id == **id))
        .count();
    if deleted > 0 {
        notes.push(format!(
            "{deleted} portfolio(s) that were in this group no longer exist, so the deposits and withdrawals saved with their snapshots are not counted."
        ));
    }
    Ok(notes)
}

pub async fn compute_selector_performance(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
) -> std::result::Result<PerformanceAnalyticsResponse, ApiError> {
    let (resolved, val) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let chosen = &resolved.selector;
    let is_part = chosen.tag_filter.is_some() || !chosen.position_ids.is_empty();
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
    let (mut scoped_txs, other_txs): (Vec<TransactionRecord>, Vec<TransactionRecord>) = all_txs
        .into_iter()
        .partition(|t| member_set.contains(t.portfolio_id.as_str()));
    let as_of = resolved.as_of_date.unwrap_or_else(latest_market_date);

    let mut nav_obs: Vec<(NaiveDate, f64)> = Vec::new();
    let mut snapshot_provenances: Vec<String> = Vec::new();
    let mut skipped_incomplete_snaps = 0_usize;
    let mut skipped_currencies: Vec<String> = Vec::new();
    let mut cash_flow_notes = Vec::new();
    // Snapshots list newest first, so the first usable one for a date supersedes the rest.
    let mut observed_dates: HashSet<NaiveDate> = HashSet::new();
    if is_part {
        cash_flow_notes.push(
            "Saved values are those of the whole portfolio or group, so there are no returns for only part of its holdings."
                .to_string(),
        );
    } else if let Some(ref gid) = chosen.group_id {
        let gsnaps = state
            .store
            .list_group_snapshots(gid)
            .await
            .map_err(map_store_error)?;
        let mut members_on: BTreeMap<NaiveDate, Vec<String>> = BTreeMap::new();
        for s in gsnaps {
            let rate = if s
                .reporting_currency
                .eq_ignore_ascii_case(&val.reporting_currency)
            {
                Some(1.0)
            } else {
                val.fx_rates_to_reporting
                    .get(&s.reporting_currency.to_ascii_uppercase())
                    .copied()
            };
            match rate {
                Some(fx) => {
                    if observed_dates.insert(s.as_of_date) {
                        nav_obs.push((s.as_of_date, s.nav * fx));
                        snapshot_provenances.push("recorded_point_in_time".to_string());
                        members_on.insert(s.as_of_date, s.member_portfolio_ids);
                    }
                }
                None => skipped_currencies.push(s.reporting_currency.clone()),
            }
        }
        members_on.insert(as_of, resolved.member_portfolio_ids.clone());
        cash_flow_notes = add_group_cash_flows(
            state,
            gid,
            &resolved.items,
            &members_on,
            other_txs,
            &mut scoped_txs,
        )
        .await?;
    } else if let Some(ref pid) = chosen.portfolio_id {
        let psnaps = state
            .store
            .list_snapshots(pid)
            .await
            .map_err(map_store_error)?;
        let psnaps = PortfolioSnapshotRecord::in_effect(psnaps);
        add_snapshot_cash_flows(&mut scoped_txs, pid, &psnaps);
        for s in psnaps {
            if s.pricing_complete == Some(false) {
                skipped_incomplete_snaps += 1;
            } else if let Some(s_nav) = s.nav.filter(|v| v.is_finite() && *v > 0.0) {
                let s_ccy = s
                    .reporting_currency
                    .as_deref()
                    .unwrap_or(&val.reporting_currency)
                    .to_ascii_uppercase();
                let conv = if s_ccy.eq_ignore_ascii_case(&val.reporting_currency) {
                    Some(1.0)
                } else if let Some(ref snap_fx) = s.fx_rates {
                    snap_fx
                        .get(&val.reporting_currency)
                        .copied()
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .map(|s_ccy_per_val| 1.0 / s_ccy_per_val)
                        .or_else(|| val.fx_rates_to_reporting.get(&s_ccy).copied())
                } else {
                    val.fx_rates_to_reporting.get(&s_ccy).copied()
                };
                if let Some(fx) = conv {
                    if observed_dates.insert(s.as_of_date) {
                        nav_obs.push((s.as_of_date, s_nav * fx));
                        snapshot_provenances.push(
                            s.snapshot_provenance
                                .clone()
                                .unwrap_or_else(|| "recorded_point_in_time".to_string()),
                        );
                    }
                }
            }
        }
    }

    let mut usd_per_unit: HashMap<String, f64> = HashMap::new();
    let rep_ccy = val.reporting_currency.to_ascii_uppercase();
    usd_per_unit.insert("USD".to_string(), 1.0);
    let usd_to_rep = if rep_ccy == "USD" {
        Some(1.0)
    } else {
        val.fx_rates_to_reporting.get("USD").copied()
    };
    if let Some(usd_to_rep) = usd_to_rep.filter(|r| *r > 0.0) {
        for (ccy, &rate_to_rep) in &val.fx_rates_to_reporting {
            if rate_to_rep > 0.0 {
                usd_per_unit.insert(ccy.to_ascii_uppercase(), rate_to_rep / usd_to_rep);
            }
        }
        usd_per_unit.insert(rep_ccy, 1.0 / usd_to_rep);
    }

    let mut resp = compute_performance_analytics(&PerformanceInput {
        scope_label: &val.scope_label,
        reporting_currency: &val.reporting_currency,
        as_of_date: as_of,
        current_valuation: Some(&val),
        transactions: &scoped_txs,
        nav_observations: &nav_obs,
        usd_per_unit: &usd_per_unit,
        benchmark_series: None,
    });
    resp.history_provenance = Some(if nav_obs.len() < 2 {
        "insufficient_history".to_string()
    } else if snapshot_provenances
        .iter()
        .any(|p| p == "hypothetical_backcast")
    {
        "hypothetical_backcast".to_string()
    } else if snapshot_provenances
        .iter()
        .any(|p| p == "backfilled_from_current")
    {
        "backfilled_from_current".to_string()
    } else {
        "recorded_point_in_time".to_string()
    });
    let mut prereqs = std::mem::take(&mut resp.prerequisites);
    if nav_obs.len() < 2 {
        prereqs.push(
            "TWR & Drawdown require at least 2 complete dated portfolio snapshots with prices and FX (Nami never fabricates backcast history from today's units)."
                .to_string(),
        );
    }
    if resp.mwr_xirr.is_none() {
        prereqs.push(
            "XIRR (money-weighted return) requires at least 30 days between the first and last dated NAV, positive start/end NAV, and recorded external cash flows."
                .to_string(),
        );
    }
    if !skipped_currencies.is_empty() {
        let count = skipped_currencies.len();
        skipped_currencies.sort();
        skipped_currencies.dedup();
        prereqs.push(format!(
            "Excluded {count} group snapshot(s) recorded in {} because no FX rate to {} is available.",
            skipped_currencies.join(", "),
            val.reporting_currency
        ));
    }
    if skipped_incomplete_snaps > 0 {
        prereqs.push(format!(
            "Excluded the value of {skipped_incomplete_snaps} snapshot(s) with missing prices from TWR/XIRR/drawdown calculation. Their cash flows still count."
        ));
    }
    prereqs.extend(cash_flow_notes);
    resp.prerequisites = prereqs;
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
    let mut response = compute_book_reverse_stress(
        &state.deps,
        &risk_book,
        &val.reporting_currency,
        Some(val.modeled_capital()),
        Some(liquid_assets),
        req.target_loss_pct,
        req.target_loss_reporting,
        req.horizon_weeks,
        &req.allowed_factors,
        resolved.as_of_date,
    )
    .await
    .map_err(map_free_engine_error)?;
    response.nav_reporting = Some(val.nav);
    Ok(response)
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
        let pack = compute_stress_pack_as_of(&state.deps, &book, None, resolved.as_of_date)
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
                let pnl_rep = val.modeled_capital() * sc.total_pnl;
                StressMatrixCell {
                    scenario_key: sc.key,
                    scenario_name: sc.name,
                    pnl_pct: sc.total_pnl,
                    pnl_reporting: pnl_rep,
                    stressed_nav_reporting: (val.nav + pnl_rep).max(0.0),
                }
            })
            .collect();
        let remaining_liquid_worst = (liquid + val.modeled_capital() * worst_pct).max(0.0);
        rows.push(StressMatrixRow {
            scope_label: val.scope_label,
            reporting_currency: val.reporting_currency,
            starting_nav: val.nav,
            remaining_liquid_worst,
            worst_pnl_pct: worst_pct,
            cells,
        });
    }
    Ok(rows)
}

// ============================================================================
// Executable-Share Household Optimization & Drift (Phase 11)
// ============================================================================

/// Extract the risk-book proxy tickers (with fractional shares) representing a valued position.
/// Preserves exact proxy-to-actual mapping so household constraints (preserve_wrappers, tag_bounds,
/// sector_bounds, currency_bounds, asset_class_bounds, owner_isolation) apply to proxied mutual
/// funds, pensions, and non-USD cash instead of silently missing their risk-book tickers.
fn risk_proxy_entries_for_position(pos: &nami_core::wealth::ValuedPosition) -> Vec<(String, f64)> {
    let tk = pos.ticker.trim().to_ascii_uppercase();
    if pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::DirectModeled {
        if pos.asset_class.is_cash_like() {
            return vec![(CASH_TICKER.to_string(), 1.0)];
        }
        return vec![(tk, 1.0)];
    }
    if pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled {
        if let Some(summary) = pos.risk_proxy_summary.as_deref() {
            if let (Some(l), Some(r)) = (summary.find('('), summary.rfind(')')) {
                let inner = &summary[l + 1..r];
                let body = inner.split(';').next().unwrap_or(inner);
                let mut out = Vec::new();
                for part in body.split('+') {
                    let toks: Vec<&str> = part.split_whitespace().collect();
                    if toks.len() >= 2 {
                        let ptk = toks[0].trim().to_ascii_uppercase();
                        let pct_str = toks[1].trim().trim_end_matches('%');
                        if let Ok(pct) = pct_str.parse::<f64>() {
                            if pct.is_finite() && pct > 0.0 {
                                out.push((ptk, pct / 100.0));
                            }
                        }
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }
    vec![(tk, 1.0)]
}

/// Run optimization with full household constraints + exact executable share counts
/// (current shares -> target shares -> shares to buy/sell + residual cash + post-rounding vol/stress).
pub async fn run_wealth_optimization(
    state: &AppState,
    req: &PortfolioOptimizeRequest,
    progress: &dyn nami_core::traits::ProgressSink,
) -> std::result::Result<PortfolioOptimizeResponse, ApiError> {
    let parsed_as_of = match req.as_of_date.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map_err(|_| ApiError::unprocessable("as_of_date must be YYYY-MM-DD."))?;
            validate_market_date(parsed, latest_market_date())
                .map_err(|e| ApiError::unprocessable(e.to_string()))?;
            Some(parsed)
        }
        _ => None,
    };
    let selector = UnifiedPortfolioSelector {
        portfolio_id: req.saved_portfolio_id.clone(),
        group_id: req.group_id.clone(),
        dynamic_group_id: req.dynamic_group_id.clone(),
        portfolio_ids: req.portfolio_ids.clone(),
        tag_filter: req.tag_filter.clone(),
        position_ids: req.position_ids.clone(),
        snapshot_id: req.snapshot_id.clone(),
        portfolio_key: req.portfolio_key.clone(),
        portfolio_holdings: req.portfolio_holdings.clone(),
        portfolio_name: req.portfolio_name.clone(),
        reporting_currency: req.reporting_currency.clone(),
        as_of_date: parsed_as_of,
        include_proxies: req.include_proxies.unwrap_or(true),
        privacy_mode: req.privacy_mode.unwrap_or(false),
    };

    let (resolved, val) = evaluate_selector_mtm_with_nav(
        state,
        &selector,
        HashMap::new(),
        req.portfolio_nav.filter(|v| v.is_finite() && *v > 0.0),
    )
    .await?;
    let risk_book =
        risk_portfolio_from_valuation(&val, req.benchmark.clone().or(resolved.benchmark))?;
    // `risk_book.holdings` are normalized over the modeled sleeve (`risk_total` in valuation.rs,
    // which sums `reporting_market_value * proxy_weight` over non-liability DirectModeled and
    // included ProxyModeled positions). Size the executable share plan on that exact modeled
    // sleeve capital whenever unmodeled assets or liabilities exist so locked NISA/Retirement
    // funds reconcile to 0.00% drift and unmodeled/liability balances are never traded.
    let modeled_nav_reporting = val.modeled_capital();
    let nav_reporting = req
        .portfolio_nav
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(modeled_nav_reporting);

    let hc: HouseholdOptimizerConstraints = req.household_constraints.clone().unwrap_or_default();
    let rounding_mode = req.share_rounding_mode.unwrap_or(hc.share_rounding_mode);

    // Build proxy-to-actual mapping table so proxied funds/pensions stay transparent in trade plans.
    let mut proxy_mappings: Vec<ProxyTradeMapping> = Vec::new();
    for pos in &val.positions {
        if pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled {
            for (ptk, frac) in risk_proxy_entries_for_position(pos) {
                if !ptk.eq_ignore_ascii_case(&pos.ticker) {
                    proxy_mappings.push(ProxyTradeMapping {
                        actual_ticker: pos.ticker.clone(),
                        instrument_name: pos.instrument_name.clone(),
                        proxy_ticker: ptk.clone(),
                        proxy_weight: frac,
                        note: format!(
                            "Risk proxy {ptk} ({:.0}%) represents actual instrument {} ({}); execute trades in {} rather than the proxy ETF.",
                            frac * 100.0,
                            pos.instrument_name,
                            pos.ticker,
                            pos.ticker
                        ),
                    });
                }
            }
        }
    }

    // Compile Household constraints into locked tickers + linear GroupWeightBounds!
    let mut locked_tickers = req.locked_tickers.clone();
    let mut extra_group_bounds: Vec<GroupWeightBound> = Vec::new();
    let mut household_notes: Vec<String> = Vec::new();
    if (modeled_nav_reporting - val.nav).abs() > 1.0 && req.portfolio_nav.is_none() {
        household_notes.push(format!(
            "Executable trade plan sized on modeled risk-sleeve capital ({:.0} {} of {:.0} {} total NAV); unmodeled assets and liabilities remain untouched on the balance sheet.",
            modeled_nav_reporting, val.reporting_currency, val.nav, val.reporting_currency
        ));
    }
    let mut binding_by_ticker: HashMap<String, Vec<String>> = HashMap::new();

    let push_risk_tickers = |pos: &nami_core::wealth::ValuedPosition, dst: &mut Vec<String>| {
        for (rtk, _) in risk_proxy_entries_for_position(pos) {
            if risk_book.holdings.contains_key(&rtk)
                && !dst.iter().any(|x| x.eq_ignore_ascii_case(&rtk))
            {
                dst.push(rtk);
            }
        }
    };

    // Preserve wrappers (e.g., NISA, Retirement) -> lock tickers (including proxy tickers) inside those wrappers!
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
                for (rtk, _) in risk_proxy_entries_for_position(pos) {
                    if rtk == CASH_TICKER || !risk_book.holdings.contains_key(&rtk) {
                        continue;
                    }
                    if !locked_tickers.iter().any(|x| x.eq_ignore_ascii_case(&rtk)) {
                        locked_tickers.push(rtk.clone());
                    }
                    binding_by_ticker.entry(rtk).or_default().push(format!(
                        "Wrapper preserved ({} — {})",
                        pos.tax_wrapper.as_deref().unwrap_or("Protected"),
                        pos.ticker
                    ));
                }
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
        let mut allowed_risk_tks: HashSet<String> = HashSet::new();
        for pos in &val.positions {
            let in_scope = pos.tags.iter().any(|t| {
                let low = t.trim().to_ascii_lowercase();
                allowed_low.contains(&low)
                    || low
                        .split_once(':')
                        .is_some_and(|(_, v)| allowed_low.contains(&v.trim().to_string()))
            });
            if in_scope {
                for (rtk, _) in risk_proxy_entries_for_position(pos) {
                    allowed_risk_tks.insert(rtk);
                }
            }
        }
        for rtk in risk_book.holdings.keys() {
            if !allowed_risk_tks.contains(rtk) {
                if !locked_tickers.iter().any(|x| x.eq_ignore_ascii_case(rtk)) {
                    locked_tickers.push(rtk.clone());
                }
                binding_by_ticker
                    .entry(rtk.clone())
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
                push_risk_tickers(pos, &mut tks);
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

    // Sector, AssetClass (snake_case & Debug compatible), Currency bounds
    for (sec, (mn, mx)) in &hc.sector_bounds {
        let mut tks: Vec<String> = Vec::new();
        for p in &val.positions {
            if p.sector
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(sec))
            {
                push_risk_tickers(p, &mut tks);
            }
        }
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
        let mut tks: Vec<String> = Vec::new();
        for p in &val.positions {
            if p.original_currency.eq_ignore_ascii_case(ccy) {
                push_risk_tickers(p, &mut tks);
            }
        }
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
        let mut tks: Vec<String> = Vec::new();
        for p in &val.positions {
            let snake = p.asset_class.as_str().to_ascii_lowercase();
            let dbg = format!("{:?}", p.asset_class).to_ascii_lowercase();
            if snake == low || dbg == low {
                push_risk_tickers(p, &mut tks);
            }
        }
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
            if pos.is_liability
                || pos.asset_class == nami_core::wealth::AssetClass::Liability
                || pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::Unmodeled
                || (pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled
                    && !selector.include_proxies)
            {
                continue;
            }
            let owner = pos
                .owner_label
                .clone()
                .unwrap_or_else(|| "Unassigned".to_string());
            let e = by_owner.entry(owner).or_insert_with(|| (Vec::new(), 0.0));
            push_risk_tickers(pos, &mut e.0);
            let mv = pos.reporting_market_value.unwrap_or(0.0);
            let pw: f64 = risk_proxy_entries_for_position(pos)
                .into_iter()
                .map(|(_, frac)| frac)
                .sum();
            if modeled_nav_reporting > 1e-6 {
                e.1 += (mv * pw) / modeled_nav_reporting;
            }
        }
        if by_owner.len() > 1 {
            let has_candidates = !req.candidate_tickers.is_empty();
            for (owner, (tks, w_sum)) in by_owner {
                if !tks.is_empty() {
                    // Cap every owner's existing positions at their exact starting capital so no
                    // cross-owner inflow can ever occur; only impose a floor when no unassigned
                    // candidate sleeves are being introduced (otherwise the funding owner deploys
                    // part of its own capital into new candidate hedges).
                    extra_group_bounds.push(GroupWeightBound {
                        label: format!("Owner capital ({owner})"),
                        tickers: tks,
                        min_weight: if has_candidates {
                            None
                        } else {
                            Some((w_sum - 0.001).max(0.0))
                        },
                        max_weight: Some(w_sum.min(1.0)),
                    });
                }
            }
            household_notes.push(
                "Owner isolation active: total capital per owner is capped at starting ownership so no cross-owner transfers are proposed.".to_string(),
            );
        }
    }

    if hc.available_cash_only {
        household_notes.push(
            "Available-cash-only funding active: per-account buys cannot exceed each account's own cash + same-account sell proceeds.".to_string(),
        );
    }

    // Build live executable quotes map & per-account cash seeds (never cross-netting across accounts
    // and never pooling distinct accounts or distinct proxy-mapped instruments like ETH vs ETHX!).
    let mut quotes: IndexMap<String, ExecutablePositionQuote> = IndexMap::new();
    let mut weight_only_tickers: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut account_cash_seeds: IndexMap<String, AccountCashSeed> = IndexMap::new();
    let allowed_tag_low: Vec<String> = hc
        .optimize_only_tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    for pos in &val.positions {
        let acct_key = pos
            .account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| pos.portfolio_name.clone());
        let seed = account_cash_seeds
            .entry(acct_key.clone())
            .or_insert_with(|| AccountCashSeed {
                account: acct_key.clone(),
                owner: pos.owner_label.clone(),
                currency: val.reporting_currency.clone(),
                available_cash_reporting: 0.0,
            });
        if pos.asset_class.is_cash_like() {
            if let Some(mv) = pos.reporting_market_value {
                seed.available_cash_reporting += mv;
            }
        }

        let tk = if pos.asset_class.is_cash_like() {
            CASH_TICKER.to_string()
        } else {
            pos.ticker.to_ascii_uppercase()
        };
        let is_weight_only = pos.pricing_status == nami_core::wealth::PricingStatus::WeightOnly;
        if is_weight_only && tk != CASH_TICKER {
            weight_only_tickers.insert(tk.clone());
        } else {
            weight_only_tickers.remove(&tk);
        }
        let lot_locked_wrapper = !preserve_lower.is_empty()
            && (pos
                .tax_wrapper
                .as_deref()
                .is_some_and(|w| preserve_lower.contains(&w.trim().to_ascii_lowercase()))
                || pos
                    .tags
                    .iter()
                    .any(|t| preserve_lower.contains(&t.trim().to_ascii_lowercase())));
        let lot_locked_tags = !allowed_tag_low.is_empty()
            && !pos.tags.iter().any(|t| {
                let low = t.trim().to_ascii_lowercase();
                allowed_tag_low.contains(&low)
                    || low
                        .split_once(':')
                        .is_some_and(|(_, v)| allowed_tag_low.contains(&v.trim().to_string()))
            });
        let lot_locked = lot_locked_wrapper || lot_locked_tags;

        let direct_lot = AccountLotQuote {
            account: acct_key.clone(),
            owner: pos.owner_label.clone(),
            tax_wrapper: pos.tax_wrapper.clone(),
            instrument_id: pos.instrument_id.clone(),
            actual_ticker: tk.clone(),
            instrument_name: pos.instrument_name.clone(),
            currency: pos.original_currency.clone(),
            mark_price_local: pos.current_price_local,
            fx_rate_to_reporting: pos.fx_rate_to_reporting,
            unit_multiplier: pos.unit_multiplier,
            current_shares: if is_weight_only {
                None
            } else {
                Some(pos.quantity)
            },
            current_mtm_reporting: pos.reporting_market_value.unwrap_or(0.0),
            locked: lot_locked,
            is_proxy_mapped: false,
            proxy_weight: 1.0,
        };

        let entry = quotes
            .entry(tk.clone())
            .or_insert_with(|| ExecutablePositionQuote {
                ticker: tk.clone(),
                instrument_name: pos.instrument_name.clone(),
                currency: pos.original_currency.clone(),
                mark_price_local: pos.current_price_local,
                fx_rate_to_reporting: pos.fx_rate_to_reporting,
                unit_multiplier: pos.unit_multiplier,
                current_shares: if is_weight_only { None } else { Some(0.0) },
                current_mtm_reporting: Some(0.0),
                account_scope: Some(acct_key.clone()),
                owner_scope: pos.owner_label.clone(),
                binding_constraints: binding_by_ticker.get(&tk).cloned().unwrap_or_default(),
                account_lots: Vec::new(),
            });
        if !is_weight_only {
            entry.current_shares = Some(entry.current_shares.unwrap_or(0.0) + pos.quantity);
        }
        entry.current_mtm_reporting = Some(
            entry.current_mtm_reporting.unwrap_or(0.0) + pos.reporting_market_value.unwrap_or(0.0),
        );
        if tk != CASH_TICKER {
            entry.account_lots.push(direct_lot);
        }

        // Register proxy risk tickers (e.g. ETHX-USD -> ETH-USD, ACWI for Rakuten AC, EFA for DC Pension)
        // as distinct `AccountLotQuote` entries carrying the actual instrument's ticker, ID, price,
        // units, and account — NEVER merging ETHX token units onto direct ETH-USD!
        if pos.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled {
            let proxy_entries = risk_proxy_entries_for_position(pos);
            let is_single_proxy = proxy_entries.len() == 1;
            for (ptk, frac) in proxy_entries {
                if ptk.eq_ignore_ascii_case(&tk) || ptk == CASH_TICKER {
                    continue;
                }
                let proxy_lot = AccountLotQuote {
                    account: acct_key.clone(),
                    owner: pos.owner_label.clone(),
                    tax_wrapper: pos.tax_wrapper.clone(),
                    instrument_id: pos.instrument_id.clone(),
                    actual_ticker: tk.clone(),
                    instrument_name: pos.instrument_name.clone(),
                    currency: pos.original_currency.clone(),
                    mark_price_local: if is_single_proxy {
                        pos.current_price_local
                    } else {
                        None
                    },
                    fx_rate_to_reporting: pos.fx_rate_to_reporting,
                    unit_multiplier: if is_single_proxy {
                        pos.unit_multiplier
                    } else {
                        1.0
                    },
                    current_shares: if is_single_proxy && pos.current_price_local.is_some() {
                        Some(pos.quantity)
                    } else {
                        None
                    },
                    current_mtm_reporting: pos.reporting_market_value.unwrap_or(0.0) * frac,
                    locked: lot_locked,
                    is_proxy_mapped: true,
                    proxy_weight: frac,
                };
                let already_existed = quotes.contains_key(&ptk);
                let p_entry =
                    quotes
                        .entry(ptk.clone())
                        .or_insert_with(|| ExecutablePositionQuote {
                            ticker: ptk.clone(),
                            instrument_name: format!("{} (proxy {})", pos.instrument_name, ptk),
                            currency: pos.original_currency.clone(),
                            mark_price_local: if is_single_proxy {
                                pos.current_price_local
                            } else {
                                None
                            },
                            fx_rate_to_reporting: pos.fx_rate_to_reporting,
                            unit_multiplier: if is_single_proxy {
                                pos.unit_multiplier
                            } else {
                                1.0
                            },
                            current_shares: if is_single_proxy && pos.current_price_local.is_some()
                            {
                                Some(0.0)
                            } else {
                                None
                            },
                            current_mtm_reporting: Some(0.0),
                            account_scope: Some(acct_key.clone()),
                            owner_scope: pos.owner_label.clone(),
                            binding_constraints: binding_by_ticker
                                .get(&ptk)
                                .cloned()
                                .unwrap_or_default(),
                            account_lots: Vec::new(),
                        });
                // Never merge a proxy-mapped instrument's token units into a distinct direct instrument's share count!
                if !already_existed && is_single_proxy && pos.current_price_local.is_some() {
                    p_entry.current_shares =
                        Some(p_entry.current_shares.unwrap_or(0.0) + pos.quantity);
                } else if already_existed {
                    p_entry.current_shares = None;
                }
                p_entry.current_mtm_reporting = Some(
                    p_entry.current_mtm_reporting.unwrap_or(0.0)
                        + pos.reporting_market_value.unwrap_or(0.0) * frac,
                );
                p_entry.account_lots.push(proxy_lot);
            }
        }
    }

    // Fetch live prices for candidate tickers not already in `quotes` AND for weight-only
    // holdings whose daily marks were skipped by `evaluate_positions_mtm`, so both existing
    // weight-mode books and new hedge candidates get exact share counts. Actual-holdings
    // positions with `PricingStatus::Missing` are deliberately NOT refetched here so missing
    // marks remain fail-closed (`missing_mark_or_fx`).
    let mut fetch_quote_tickers: Vec<String> = req
        .candidate_tickers
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != CASH_TICKER && !quotes.contains_key(s))
        .collect();
    for tk in &weight_only_tickers {
        if quotes.get(tk).is_some_and(|q| q.mark_price_local.is_none())
            && !fetch_quote_tickers.iter().any(|x| x == tk)
        {
            fetch_quote_tickers.push(tk.clone());
        }
    }
    if !fetch_quote_tickers.is_empty() {
        let as_of = resolved.as_of_date.unwrap_or_else(latest_market_date);
        let start = as_of - chrono::Duration::days(14);
        let end = as_of + chrono::Duration::days(1);
        let market = state.deps.market.as_ref();
        let prices = market
            .fetch_daily_prices(&fetch_quote_tickers, Some(start), Some(end), None, false)
            .await;
        let quote_units = nami_data::resolve_quote_units(&fetch_quote_tickers, market).await;
        if let (Ok(mat), Ok(quote_units)) = (prices, quote_units) {
            let usd_to_rep = val.fx_rates_to_reporting.get("USD").copied();
            for tk in &fetch_quote_tickers {
                if let Some(vals) = mat.col_values(tk) {
                    if let Some(px) = vals.into_iter().rev().find(|v| v.is_finite() && *v > 0.0) {
                        let (ccy, minor_scale) = nami_data::fx::minor_unit_scale(&quote_units[tk]);
                        let fx_opt = if ccy.eq_ignore_ascii_case(&val.reporting_currency) {
                            Some(1.0)
                        } else {
                            val.fx_rates_to_reporting
                                .get(ccy)
                                .copied()
                                .or(if ccy == "USD" { usd_to_rep } else { None })
                        };
                        let scaled_px = px * minor_scale;
                        if let Some(existing) = quotes.get_mut(tk) {
                            existing.currency = ccy.to_string();
                            existing.mark_price_local = Some(scaled_px);
                            existing.fx_rate_to_reporting = fx_opt;
                        } else {
                            quotes.insert(
                                tk.clone(),
                                ExecutablePositionQuote {
                                    ticker: tk.clone(),
                                    instrument_name: tk.clone(),
                                    currency: ccy.to_string(),
                                    mark_price_local: Some(scaled_px),
                                    fx_rate_to_reporting: fx_opt,
                                    unit_multiplier: 1.0,
                                    current_shares: Some(0.0),
                                    current_mtm_reporting: Some(0.0),
                                    account_scope: None,
                                    owner_scope: None,
                                    binding_constraints: Vec::new(),
                                    account_lots: Vec::new(),
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    let usd_to_rep_opt = if val.reporting_currency.eq_ignore_ascii_case("USD") {
        Some(1.0)
    } else {
        val.fx_rates_to_reporting
            .get("USD")
            .copied()
            .filter(|r| r.is_finite() && *r > 0.0)
    };
    let usd_to_rep = usd_to_rep_opt.unwrap_or(1.0);
    let min_trade_rep = hc.min_trade_amount_usd.unwrap_or(25.0) * usd_to_rep;
    let is_hypothetical_weights = !val.positions.is_empty()
        && val
            .positions
            .iter()
            .all(|p| p.pricing_status == nami_core::wealth::PricingStatus::WeightOnly);
    let has_declared_nav = !is_hypothetical_weights
        || req.portfolio_nav.is_some_and(|v| v.is_finite() && v > 0.0)
        || resolved
            .hypothetical_nav_reporting
            .is_some_and(|_| resolved.selector.portfolio_id.is_some());

    let exec_input = ExecutablePlanInput {
        reporting_currency: val.reporting_currency.clone(),
        current_nav_reporting: nav_reporting,
        usd_to_reporting_rate: usd_to_rep_opt,
        rounding_mode,
        min_trade_amount_reporting: min_trade_rep,
        quotes,
        household_notes,
        account_cash_seeds: account_cash_seeds.into_values().collect(),
        available_cash_only: hc.available_cash_only,
        owner_isolation: hc.owner_isolation,
        proxy_mappings,
        is_hypothetical_weights,
        has_declared_nav,
    };

    let engine_req = OptimizePortfolioEngineRequest {
        portfolio: risk_book,
        portfolio_key: resolved
            .selector
            .group_id
            .as_ref()
            .map(|g| format!("group:{g}"))
            .or_else(|| {
                resolved
                    .selector
                    .portfolio_id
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

    let mut resp = optimize_portfolio_extended(
        &state.deps,
        &engine_req,
        &extra_group_bounds,
        Some(exec_input),
        progress,
    )
    .await
    .map_err(map_free_engine_error)?;

    // Merge full MTM valuation RunManifest (pricing close, FX close, coverage, affected instruments,
    // holdings basis, input_pin_hash) with the factor model's weekly bar date and data source!
    if let Some(mut vm) = val.run_manifest {
        let factor_date = resp
            .run_manifest
            .as_ref()
            .and_then(|m| m.effective_factor_date.clone())
            .unwrap_or_else(|| resp.as_of.clone());
        let events_ver = resp
            .run_manifest
            .as_ref()
            .and_then(|m| m.events_version.clone());
        vm.effective_factor_date = Some(factor_date.clone());
        vm.curated_snapshot_as_of = resp
            .run_manifest
            .as_ref()
            .and_then(|m| m.curated_snapshot_as_of.clone());
        if events_ver.is_some() {
            vm.events_version = events_ver;
        }
        if let Some(ref pricing_d) = vm.effective_pricing_date {
            if pricing_d != &factor_date {
                let note = format!(
                    "Weekly factor bar ({factor_date}, Monday-snapped 1wk close) differs from daily MTM close ({pricing_d}); both effective dates are reported explicitly."
                );
                if !vm.assumptions.iter().any(|a| a == &note) {
                    vm.assumptions.push(note);
                }
            }
        }
        resp.run_manifest = Some(vm);
    }

    // Stamp authoritative scope identity on every wealth optimizer response (Phase 82).
    resp.group_id = resolved.selector.group_id;
    resp.portfolio_id = resolved.selector.portfolio_id;
    resp.portfolio_key = req.portfolio_key.clone();
    resp.scope_kind = Some(if resp.group_id.is_some() {
        "group".to_string()
    } else if resp.portfolio_id.is_some() {
        "saved".to_string()
    } else if req
        .portfolio_holdings
        .as_ref()
        .is_some_and(|h| !h.is_empty())
    {
        "custom".to_string()
    } else if resp.portfolio_key.is_some() {
        "sample".to_string()
    } else {
        "custom".to_string()
    });
    let mut members: Vec<String> = val
        .positions
        .iter()
        .map(|p| p.portfolio_id.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();
    members.sort();
    members.dedup();
    resp.member_portfolio_ids = members;

    Ok(resp)
}

pub async fn compute_saved_optimization_drift(
    state: &AppState,
    optimization_id: &str,
    rounding_mode: ShareRoundingMode,
) -> std::result::Result<AllocationDriftResponse, ApiError> {
    let mut saved = state
        .store
        .get_optimization(optimization_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved optimization '{optimization_id}' not found."))
        })?;
    // Revalidate legacy or saved runs before reusing their target weights for drift/rebalancing.
    revalidate_saved_optimization(&mut saved.response);
    if !saved
        .response
        .trade_ready
        .unwrap_or(saved.response.feasible)
        || saved.response.is_relaxed_illustration.unwrap_or(false)
    {
        return Err(ApiError::unprocessable(format!(
            "Saved optimization '{}' failed constraint revalidation ({}) and cannot be used as an active rebalance target.",
            saved.name,
            saved
                .response
                .conflicting_constraints
                .first()
                .cloned()
                .unwrap_or_else(|| saved.response.solver_status.clone())
        )));
    }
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
                prices_rep.insert(pos.ticker.to_ascii_uppercase(), (px * unit_m) * fx);
            }
        }
    }
    Ok(compute_allocation_drift(
        &saved.id,
        &saved.name,
        &val.reporting_currency,
        &saved.target_weights,
        &val.risk_weights,
        Some(val.modeled_capital()),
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
    /// Things to know before reading the result, such as trades that need borrowed cash.
    #[serde(default)]
    pub notes: Vec<String>,
}

fn check_what_if_action(action: &WhatIfAction) -> std::result::Result<(), ApiError> {
    let positive = |name: &str, v: f64| {
        if v.is_finite() && v > 0.0 {
            Ok(())
        } else {
            Err(ApiError::unprocessable(format!(
                "'{name}' must be a number above zero."
            )))
        }
    };
    let finite = |name: &str, v: f64| {
        if v.is_finite() {
            Ok(())
        } else {
            Err(ApiError::unprocessable(format!(
                "'{name}' must be a number."
            )))
        }
    };
    match action {
        WhatIfAction::BuyShares {
            shares,
            price_local,
            ..
        }
        | WhatIfAction::SellShares {
            shares,
            price_local,
            ..
        } => {
            positive("shares", *shares)?;
            price_local.map_or(Ok(()), |px| positive("price_local", px))
        }
        WhatIfAction::SetWeight { weight, .. } => finite("weight", *weight),
        WhatIfAction::Cashflow {
            amount_reporting, ..
        } => finite("amount_reporting", *amount_reporting),
        WhatIfAction::FxOverride {
            rate_to_reporting, ..
        } => positive("rate_to_reporting", *rate_to_reporting),
        WhatIfAction::PriceShock { pct_change, .. } => {
            finite("pct_change", *pct_change)?;
            if *pct_change < -1.0 {
                return Err(ApiError::unprocessable(
                    "'pct_change' is a fraction (-0.2 for a 20% fall) and cannot be below -1.",
                ));
            }
            Ok(())
        }
        WhatIfAction::RebalanceToTarget { target_weights } => target_weights
            .values()
            .try_for_each(|w| finite("target_weights", *w)),
    }
}

/// Holdings being edited by a What-If run, always in shares so that every action
/// (buy, cash flow, price shock, target weight) means the same thing for every book.
struct WhatIfBook<'a> {
    state: &'a AppState,
    instruments: Vec<InstrumentRecord>,
    opts: MtmOptions,
    items: Vec<PositionContext>,
}

fn simulated_position(ticker: &str, quantity: f64) -> PositionRecord {
    PositionRecord::from_legacy_entry(
        "what_if",
        ticker,
        quantity,
        PortfolioHoldingsMode::Shares,
        None,
        Some("Simulated"),
        Utc::now(),
    )
}

impl WhatIfBook<'_> {
    async fn value_items(
        &self,
        items: &[PositionContext],
    ) -> std::result::Result<PortfolioValuationResponse, ApiError> {
        evaluate_positions_mtm(
            items,
            &self.instruments,
            &[],
            self.state.deps.market.as_ref(),
            &self.opts,
        )
        .await
        .map_err(map_free_engine_error)
    }

    async fn value(&self) -> std::result::Result<PortfolioValuationResponse, ApiError> {
        self.value_items(&self.items).await
    }

    fn context(position: PositionRecord) -> PositionContext {
        PositionContext {
            portfolio_id: "what_if".to_string(),
            portfolio_name: "Simulated".to_string(),
            portfolio_tags: vec!["what-if".to_string()],
            position,
            lineage_note: None,
            units_recorded_on: None,
        }
    }

    fn push(&mut self, position: PositionRecord) {
        self.items.push(Self::context(position));
    }

    fn lots(&self, ticker: &str) -> Vec<usize> {
        let wanted = ticker.trim();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, c)| c.position.ticker.trim().eq_ignore_ascii_case(wanted))
            .map(|(at, _)| at)
            .collect()
    }

    fn held_lots(&self, ticker: &str) -> std::result::Result<Vec<usize>, ApiError> {
        let lots = self.lots(ticker);
        if lots.is_empty() {
            return Err(ApiError::unprocessable(format!(
                "'{}' is not held in this selection.",
                ticker.trim()
            )));
        }
        Ok(lots)
    }

    /// One unit valued in the reporting currency, and its local price when it has one. An
    /// error when no price or FX rate exists.
    async fn price_unit(
        &self,
        mut position: PositionRecord,
    ) -> std::result::Result<(f64, Option<f64>), ApiError> {
        position.quantity = 1.0;
        let name = position.ticker.clone();
        self.value_items(&[Self::context(position)])
            .await?
            .positions
            .first()
            .and_then(|p| Some((p.reporting_market_value?, p.current_price_local)))
            .filter(|(v, _)| v.is_finite() && *v > 0.0)
            .ok_or_else(|| {
                ApiError::unprocessable(format!("No price or FX rate is available for '{name}'."))
            })
    }

    async fn unit_value(&self, position: PositionRecord) -> std::result::Result<f64, ApiError> {
        Ok(self.price_unit(position).await?.0)
    }

    fn cash_lot(&self, ccy: &str) -> Option<usize> {
        self.items.iter().position(|c| {
            c.position.asset_class == AssetClass::Cash
                && !c.position.is_liability
                && c.position.currency.eq_ignore_ascii_case(ccy)
        })
    }

    async fn add_cash(
        &mut self,
        ccy: &str,
        amount_reporting: f64,
    ) -> std::result::Result<(), ApiError> {
        let mut cash = simulated_position(&format!("CASH:{ccy}"), 0.0);
        cash.currency = ccy.to_string();
        cash.asset_class = AssetClass::Cash;
        cash.input_mode = PositionInputMode::MonetaryBalance;
        cash.valuation_method = ValuationMethod::CashPar;
        let local = amount_reporting / self.unit_value(cash.clone()).await?;
        match self.cash_lot(ccy) {
            Some(at) => self.items[at].position.quantity += local,
            None => {
                cash.quantity = local;
                self.push(cash);
            }
        }
        Ok(())
    }

    /// Trades are paid from cash and pay into it: in the currency the holding trades in when
    /// the book has such cash, else in the reporting currency.
    async fn settle(
        &mut self,
        traded_in: &str,
        amount_reporting: f64,
    ) -> std::result::Result<(), ApiError> {
        let ccy = match self.cash_lot(traded_in) {
            Some(_) => traded_in.to_ascii_uppercase(),
            None => self.opts.reporting_currency.clone(),
        };
        self.add_cash(&ccy, amount_reporting).await
    }

    async fn buy(
        &mut self,
        ticker: &str,
        shares: f64,
        price_local: Option<f64>,
        currency: Option<&str>,
    ) -> std::result::Result<(), ApiError> {
        let held = self.lots(ticker).first().copied();
        let mut unit = match held {
            Some(at) => self.items[at].position.clone(),
            None => {
                let mut p = simulated_position(ticker, 1.0);
                if let Some(ccy) = currency {
                    p.currency = ccy.trim().to_ascii_uppercase();
                }
                p
            }
        };
        let cost = match (self.price_unit(unit.clone()).await, price_local) {
            (Ok((value, Some(market))), Some(paid)) if market > 0.0 => value * paid / market,
            (Ok((value, _)), _) => value,
            // Nothing to look up, so the stated price is also what the holding is worth.
            (Err(_), Some(paid)) => {
                unit.manual_price = Some(paid);
                unit.valuation_method = ValuationMethod::ManualPrice;
                self.unit_value(unit.clone()).await?
            }
            (Err(err), None) => return Err(err),
        };
        let traded_in = unit.currency.clone();
        match held {
            Some(at) => {
                unit.quantity = self.items[at].position.quantity + shares;
                self.items[at].position = unit;
            }
            None => {
                unit.quantity = shares;
                self.push(unit);
            }
        }
        self.settle(&traded_in, -cost * shares).await
    }

    async fn sell(
        &mut self,
        ticker: &str,
        shares: f64,
        price_local: Option<f64>,
    ) -> std::result::Result<(), ApiError> {
        let lots = self.held_lots(ticker)?;
        let owned: f64 = lots
            .iter()
            .map(|&at| self.items[at].position.quantity.max(0.0))
            .sum();
        if shares > owned * (1.0 + 1e-9) {
            return Err(ApiError::unprocessable(format!(
                "Cannot sell {shares} of '{}': this selection holds {owned}.",
                ticker.trim()
            )));
        }
        let valued = self.value().await?;
        let mut left = shares;
        let mut proceeds: Vec<(String, f64)> = Vec::new();
        for &at in &lots {
            let position = &mut self.items[at].position;
            let take = left.min(position.quantity.max(0.0));
            if take <= 0.0 {
                continue;
            }
            let lot = valued
                .positions
                .iter()
                .find(|p| p.position_id == position.position_id);
            let Some(value) = lot.and_then(|p| p.reporting_market_value) else {
                return Err(ApiError::unprocessable(format!(
                    "No price or FX rate is available for '{}'.",
                    position.ticker
                )));
            };
            let part = take / position.quantity;
            let price_ratio = match (price_local, lot.and_then(|p| p.current_price_local)) {
                (Some(px), Some(market)) if market > 0.0 => px / market,
                _ => 1.0,
            };
            proceeds.push((position.currency.clone(), value * part * price_ratio));
            position.quantity -= take;
            if let Some(total) = position.manual_market_value.as_mut() {
                *total *= 1.0 - part;
            }
            left -= take;
        }
        for &at in lots.iter().rev() {
            if self.items[at].position.quantity.abs() <= 1e-12 {
                self.items.remove(at);
            }
        }
        for (ccy, amount) in proceeds {
            self.settle(&ccy, amount).await?;
        }
        Ok(())
    }

    async fn weights_to_shares(
        &mut self,
        before: &PortfolioValuationResponse,
    ) -> std::result::Result<(), ApiError> {
        let all_weights = !self.items.is_empty()
            && self
                .items
                .iter()
                .all(|c| c.position.input_mode == PositionInputMode::Weight);
        if !all_weights {
            return Ok(());
        }
        let mut units = Vec::with_capacity(self.items.len());
        for ctx in &self.items {
            let mut unit = simulated_position(&ctx.position.ticker, 1.0);
            unit.position_id = ctx.position.position_id.clone();
            units.push(Self::context(unit));
        }
        let priced = self.value_items(&units).await?;
        for (ctx, unit) in self.items.iter_mut().zip(units) {
            let find = |val: &PortfolioValuationResponse| {
                val.positions
                    .iter()
                    .find(|p| p.position_id == ctx.position.position_id)
                    .and_then(|p| p.reporting_market_value)
            };
            let (Some(value), Some(unit_value)) =
                (find(before), find(&priced).filter(|v| *v > 0.0))
            else {
                return Err(ApiError::unprocessable(format!(
                    "No price or FX rate is available for '{}'.",
                    ctx.position.ticker
                )));
            };
            let unit = unit.position;
            ctx.position.quantity = value / unit_value;
            ctx.position.input_mode = unit.input_mode;
            ctx.position.currency = unit.currency;
            ctx.position.asset_class = unit.asset_class;
            ctx.position.valuation_method = unit.valuation_method;
            ctx.position.unit_multiplier = unit.unit_multiplier;
        }
        Ok(())
    }

    /// Resize every lot of `ticker` so together they are worth `target`, opening the
    /// position when it is not held. The difference is settled in cash.
    async fn set_value(&mut self, ticker: &str, target: f64) -> std::result::Result<(), ApiError> {
        let lots = self.lots(ticker);
        let held: f64 = if lots.is_empty() {
            0.0
        } else {
            let valued = self.value().await?;
            lots.iter()
                .filter_map(|&at| {
                    let id = &self.items[at].position.position_id;
                    valued
                        .positions
                        .iter()
                        .find(|p| &p.position_id == id)
                        .and_then(|p| p.reporting_market_value)
                })
                .sum()
        };
        if target == 0.0 && held.abs() <= 1e-9 {
            return Ok(());
        }
        let traded_in = match lots.first() {
            Some(&at) => self.items[at].position.currency.clone(),
            None => simulated_position(ticker, 1.0).currency,
        };
        if held.abs() > 1e-9 {
            let scale = target / held;
            for at in lots {
                let position = &mut self.items[at].position;
                position.quantity *= scale;
                if let Some(total) = position.manual_market_value.as_mut() {
                    *total *= scale;
                }
            }
            return self.settle(&traded_in, held - target).await;
        }
        let position = match lots.first() {
            Some(&at) => self.items[at].position.clone(),
            None => simulated_position(ticker, 1.0),
        };
        let quantity = target / self.unit_value(position.clone()).await?;
        match lots.first() {
            Some(&at) => self.items[at].position.quantity = quantity,
            None => self.push(PositionRecord {
                quantity,
                ..position
            }),
        }
        self.settle(&traded_in, -target).await
    }

    fn is_traded(position: &PositionRecord) -> bool {
        !position.is_liability
            && position.asset_class != AssetClass::Liability
            && !position.asset_class.is_cash_like()
            && !position.ticker.trim().is_empty()
    }

    /// Make the traded holdings match `weights`, measured against those holdings plus cash.
    /// Anything not listed is sold, and what the weights leave over stays in cash.
    async fn rebalance(
        &mut self,
        weights: &IndexMap<String, f64>,
    ) -> std::result::Result<(), ApiError> {
        let valued = self.value().await?;
        let base: f64 = self
            .items
            .iter()
            .filter(|c| Self::is_traded(&c.position) || c.position.asset_class == AssetClass::Cash)
            .filter_map(|c| {
                valued
                    .positions
                    .iter()
                    .find(|p| p.position_id == c.position.position_id)
                    .and_then(|p| p.reporting_market_value)
            })
            .sum();
        let listed = |ticker: &str| {
            weights
                .keys()
                .any(|k| k.trim().eq_ignore_ascii_case(ticker.trim()))
        };
        let dropped: BTreeSet<String> = self
            .items
            .iter()
            .filter(|c| Self::is_traded(&c.position) && !listed(&c.position.ticker))
            .map(|c| c.position.ticker.trim().to_ascii_uppercase())
            .collect();
        for ticker in dropped {
            self.set_value(&ticker, 0.0).await?;
        }
        for (ticker, &weight) in weights {
            if !ticker.trim().eq_ignore_ascii_case(CASH_TICKER) {
                self.set_value(ticker, base * weight).await?;
            }
        }
        Ok(())
    }
}

pub async fn simulate_what_if_actions(
    state: &AppState,
    selector: &UnifiedPortfolioSelector,
    actions: &[WhatIfAction],
) -> std::result::Result<WhatIfSimulationResponse, ApiError> {
    actions.iter().try_for_each(check_what_if_action)?;
    let (resolved, before) = evaluate_selector_mtm(state, selector, HashMap::new()).await?;
    let instruments = state
        .store
        .list_instruments()
        .await
        .map_err(map_store_error)?;
    let mut sim = WhatIfBook {
        state,
        instruments,
        opts: MtmOptions {
            reporting_currency: before.reporting_currency.clone(),
            as_of_date: resolve_effective_market_date(
                resolved.as_of_date.unwrap_or_else(latest_market_date),
                latest_market_date(),
            ),
            scope_label: format!("{} (What-If)", before.scope_label),
            scope_kind: "what_if".to_string(),
            include_proxies: resolved.include_proxies,
            hypothetical_nav_reporting: resolved.hypothetical_nav_reporting,
            requested_as_of_date: resolved.as_of_date,
            holdings_basis: Some("what_if_simulation".to_string()),
            ..MtmOptions::default()
        },
        items: resolved.items.clone(),
    };
    sim.weights_to_shares(&before).await?;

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
                sim.buy(ticker, *shares, *price_local, currency.as_deref())
                    .await?;
            }
            WhatIfAction::SellShares {
                ticker,
                shares,
                price_local,
            } => sim.sell(ticker, *shares, *price_local).await?,
            WhatIfAction::Cashflow {
                amount_reporting,
                currency,
            } => {
                let ccy = currency
                    .as_deref()
                    .unwrap_or(&before.reporting_currency)
                    .trim()
                    .to_ascii_uppercase();
                sim.add_cash(&ccy, *amount_reporting).await?;
            }
            WhatIfAction::FxOverride {
                currency,
                rate_to_reporting,
            } => {
                if rate_to_reporting.is_finite() && *rate_to_reporting > 0.0 && usd_to_rep > 0.0 {
                    // Convert target `rate_to_reporting` into `usd_per_unit`
                    sim.opts.manual_fx_usd_per_unit.insert(
                        currency.trim().to_ascii_uppercase(),
                        *rate_to_reporting / usd_to_rep,
                    );
                }
            }
            WhatIfAction::PriceShock { ticker, pct_change } => {
                let lots = sim.held_lots(ticker)?;
                let valued = sim.value().await?;
                for at in lots {
                    let position = &mut sim.items[at].position;
                    let Some(vp) = valued
                        .positions
                        .iter()
                        .find(|p| p.position_id == position.position_id)
                    else {
                        continue;
                    };
                    if let Some(px) = vp.current_price_local {
                        // A stated price is normally unmodeled, but this is still the same
                        // holding, so it keeps its own risk.
                        if position.risk_proxy.is_none()
                            && position.valuation_method == ValuationMethod::DirectMarket
                        {
                            position.risk_proxy = Some(RiskProxyConfig {
                                mode: RiskProxyMode::EtfProxy,
                                proxy_weights: IndexMap::from([(
                                    position.ticker.trim().to_ascii_uppercase(),
                                    1.0,
                                )]),
                                ..RiskProxyConfig::default()
                            });
                        }
                        let unit_scale = vp
                            .manual_price_unit
                            .as_deref()
                            .map_or(1.0, |unit| nami_data::fx::minor_unit_scale(unit).1);
                        position.manual_price =
                            Some((px * (1.0 + pct_change) / unit_scale).max(0.0));
                        position.valuation_method = ValuationMethod::ManualPrice;
                    } else if let Some(mv) = vp.local_market_value {
                        position.manual_market_value = Some((mv * (1.0 + pct_change)).max(0.0));
                        position.valuation_method = ValuationMethod::ManualTotal;
                    }
                }
            }
            WhatIfAction::SetWeight { ticker, weight } => {
                let nav = sim.value().await?.nav;
                sim.set_value(ticker, nav * weight).await?;
            }
            WhatIfAction::RebalanceToTarget { target_weights } => {
                sim.rebalance(target_weights).await?;
            }
        }
    }
    let after = sim.value().await?;
    let mut notes = Vec::new();
    if after.cash_balance < -0.005 && after.cash_balance < before.cash_balance {
        notes.push(format!(
            "These trades need {:.2} {} more cash than the selection holds. The result shows it as borrowed cash; add a cashflow to pay it in instead.",
            before.cash_balance.min(0.0) - after.cash_balance,
            before.reporting_currency
        ));
    }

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
            let sp = compute_stress_pack_as_of(&state.deps, &b_book, None, resolved.as_of_date)
                .await
                .ok();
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
            let sp = compute_stress_pack_as_of(&state.deps, &a_book, None, resolved.as_of_date)
                .await
                .ok();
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
        notes,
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
    #[serde(default)]
    pub confirm_apply: bool,
    #[serde(default)]
    pub confirm_remove_missing: bool,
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
    let mut parse_warnings: Vec<String> = Vec::new();
    if let Some(ref raw) = input.raw_text {
        if !raw.trim().is_empty() {
            let (parsed, warns) = parse_delimited_import(raw, input.provider, "", None);
            parse_warnings.extend(warns);
            candidates.extend(parsed);
        }
    }
    if candidates.is_empty() {
        return Err(ApiError::bad_request(
            "Provide either non-empty raw_text (CSV/TSV) or structured candidates for reconciliation.",
        ));
    }

    let custom_instruments = state
        .store
        .list_instruments()
        .await
        .map_err(map_store_error)?;
    let existing_positions = effective_positions_for_portfolio(&rec);
    let mut report = reconcile_positions_with_catalog(
        &rec.id,
        &rec.name,
        &existing_positions,
        &candidates,
        &custom_instruments,
        ReconcileOptions {
            provider: input.provider,
            remove_missing: input.mark_missing_removed,
            dry_run: input.dry_run,
            default_account: rec.account.as_deref().or(Some(rec.name.as_str())),
            default_currency: rec.reporting_currency.as_deref(),
        },
    );
    if !parse_warnings.is_empty() {
        report.warnings.splice(0..0, parse_warnings);
    }

    if !input.dry_run {
        if input.mark_missing_removed
            && report.removed_count > 0
            && !input.confirm_remove_missing
            && !input.confirm_apply
        {
            return Err(ApiError::unprocessable(format!(
                "Refusing to remove {} absent position(s) without explicit confirmation. Re-run with confirm_remove_missing=true (or dry_run=true to preview first).",
                report.removed_count
            )));
        }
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
            compute_stress_pack_as_of(&state.deps, &book, None, resolved.as_of_date)
                .await
                .ok()
        } else {
            None
        }
    } else {
        None
    };

    let priced_pct = (val.coverage.directly_priced_weight
        + val.coverage.manually_valued_weight
        + val.coverage.cash_par_weight)
        * 100.0;
    let direct_pct = val.coverage.direct_modeled_weight * 100.0;
    let proxy_pct = val.coverage.proxy_modeled_weight * 100.0;
    let unmodeled_pct = val.coverage.unmodeled_weight * 100.0;
    let mut summary_lines = vec![format!(
        "{} ({}): NAV {:.2} {} (Assets {:.2}, Liabilities {:.2}, Native Cash {:.2}, Invested {:.2}, Daily P&L {}, Valued-row coverage {:.1}%, Direct modeled {:.1}%, Proxy modeled {:.1}%, Unmodeled {:.1}%).",
        val.scope_label,
        val.as_of_date,
        val.nav,
        val.reporting_currency,
        val.gross_assets,
        val.total_liabilities,
        val.cash_balance,
        val.invested_balance,
        val.daily_pnl
            .map(|d| format!("{d:+.2} {}", val.reporting_currency))
            .unwrap_or_else(|| "n/a".to_string()),
        priced_pct,
        direct_pct,
        proxy_pct,
        unmodeled_pct,
    )];
    if val.valuation_unresolved {
        summary_lines.push(format!(
            "UNRESOLVED HOUSEHOLD OVERLAP: {} conflict(s) detected; verify lineage before relying on consolidated totals.",
            val.aggregation_conflicts.len()
        ));
    }
    if val.coverage.unknown_value_count > 0 || val.coverage.missing_price_count > 0 {
        let missing_tickers: Vec<&str> = val
            .positions
            .iter()
            .filter(|p| p.pricing_status == nami_core::wealth::PricingStatus::Missing)
            .map(|p| p.ticker.as_str())
            .collect();
        summary_lines.push(format!(
            "Incomplete valuation: {} unknown-value / {} missing-price position(s) excluded from valued-row denominator{}.",
            val.coverage.unknown_value_count,
            val.coverage.missing_price_count,
            if missing_tickers.is_empty() {
                String::new()
            } else {
                format!(" ({})", missing_tickers.join(", "))
            }
        ));
    }
    if val.coverage.stale_price_count > 0 {
        let stale_tickers: Vec<&str> = val
            .positions
            .iter()
            .filter(|p| p.pricing_status == nami_core::wealth::PricingStatus::Stale)
            .map(|p| p.ticker.as_str())
            .collect();
        summary_lines.push(format!(
            "Stale prices ({}): {}.",
            val.coverage.stale_price_count,
            if stale_tickers.is_empty() {
                "see run manifest".to_string()
            } else {
                stale_tickers.join(", ")
            }
        ));
    }
    if let Some(ref m) = val.run_manifest {
        summary_lines.push(format!(
            "Provenance: pricing {} · FX {} · factor window {} · basis {}.",
            m.effective_pricing_date.as_deref().unwrap_or("n/a"),
            m.effective_fx_date.as_deref().unwrap_or("n/a"),
            m.effective_factor_date.as_deref().unwrap_or("n/a"),
            m.holdings_basis
        ));
    }
    let summary_text = summary_lines.join("\n");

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
        TagCategory::Metadata,
        TagCategory::Custom,
    ]
}

// ============================================================================
// Household Aggregation & Legacy FX-Cash Migration (Dry-Run / Apply / Revert)
// ============================================================================

struct PlannedHouseholdMigration {
    report: HouseholdMigrationReport,
    updated_portfolios: Vec<SavedPortfolioRecord>,
    extracted_unique_positions: Vec<(String, PositionRecord)>,
}

async fn plan_household_migration(
    state: &AppState,
) -> std::result::Result<PlannedHouseholdMigration, ApiError> {
    let all_portfolios = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    let active: Vec<SavedPortfolioRecord> = all_portfolios
        .into_iter()
        .filter(|p| !p.archived && !is_target_proposal_portfolio(p))
        .collect();
    let active_refs: Vec<&SavedPortfolioRecord> = active.iter().collect();

    let mut snapshot_ids: HashSet<String> = HashSet::new();
    for pf in &active {
        if is_aggregate_snapshot_portfolio(pf)
            || !detect_legacy_superset_sources(pf, &active_refs).is_empty()
        {
            snapshot_ids.insert(pf.id.clone());
        }
    }

    let source_portfolios: Vec<&SavedPortfolioRecord> = active
        .iter()
        .filter(|p| !snapshot_ids.contains(&p.id))
        .collect();
    let snapshot_portfolios: Vec<&SavedPortfolioRecord> = active
        .iter()
        .filter(|p| snapshot_ids.contains(&p.id))
        .collect();

    let mut updated_map: HashMap<String, SavedPortfolioRecord> = HashMap::new();
    let mut extracted_unique_positions: Vec<(String, PositionRecord)> = Vec::new();
    let mut changes: Vec<HouseholdMigrationChange> = Vec::new();
    let mut conflicts: Vec<AggregationConflict> = Vec::new();
    let mut legacy_fx_cash_proposals: Vec<LegacyReclassificationProposal> = Vec::new();
    let mut duplicate_positions_detected = 0usize;
    let mut unique_snapshot_positions_preserved = 0usize;

    // 1. Scan ALL source portfolios for legacy FX-ticker cash workarounds (e.g. `JPYUSD=X` as UsEquity).
    for src in &source_portfolios {
        let mut positions = effective_positions_for_portfolio(src);
        let mut modified = false;
        for pos in &mut positions {
            if let Some(prop) = detect_legacy_fx_cash_workaround(pos, &src.id, &src.name) {
                changes.push(HouseholdMigrationChange {
                    kind: "reclassify_fx_cash".to_string(),
                    portfolio_id: src.id.clone(),
                    portfolio_name: src.name.clone(),
                    summary: format!(
                        "Reclassify legacy '{}' ({:?}) -> native '{}' (Cash, MonetaryBalance, {} {:.2}).",
                        prop.current_ticker,
                        prop.current_asset_class,
                        prop.proposed_ticker,
                        prop.proposed_currency,
                        prop.proposed_quantity
                    ),
                    position_id: Some(pos.position_id.clone()),
                    retained_value_hint: Some(prop.proposed_quantity),
                });
                pos.ticker = prop.proposed_ticker.clone();
                pos.instrument_name = format!("{} Cash Deposit", prop.proposed_currency);
                pos.asset_class = AssetClass::Cash;
                pos.input_mode = PositionInputMode::MonetaryBalance;
                pos.currency = prop.proposed_currency.clone();
                pos.unit_multiplier = 1.0;
                pos.valuation_method = ValuationMethod::CashPar;
                pos.liquidity_tier = Some(nami_core::wealth::LiquidityTier::Immediate);
                pos.updated_at = Utc::now();
                legacy_fx_cash_proposals.push(prop);
                modified = true;
            }
        }
        if modified {
            let mut updated = (*src).clone();
            updated.positions = positions;
            sync_legacy_maps_from_positions(&mut updated);
            updated.updated_at = Some(Utc::now());
            updated_map.insert(updated.id.clone(), updated);
        }
    }

    // 2. Build source-position catalog for deterministic lineage linking.
    let mut source_catalog: Vec<(String, String, PositionRecord)> = Vec::new();
    for src in &source_portfolios {
        let cur = updated_map.get(&src.id).unwrap_or(*src);
        for p in effective_positions_for_portfolio(cur) {
            source_catalog.push((cur.id.clone(), cur.name.clone(), p));
        }
    }

    // 3. Reconcile reference/legacy snapshots against source accounts:
    //    - Stamp `portfolio_role = ReferenceSnapshot`
    //    - Stamp `source_portfolio_id` + `lineage_key` on matched positions
    //    - Extract any unique snapshot-only balances (e.g. standalone JPY cash) into a clean
    //      dedicated source portfolio AND link the snapshot copy back to it so adding/removing
    //      the reference view NEVER duplicates or drops balances!
    let mut uncertain_rows: Vec<HouseholdMigrationChange> = Vec::new();
    for snap in &snapshot_portfolios {
        let mut snap_updated = (*snap).clone();
        let mut snap_positions = effective_positions_for_portfolio(snap);
        let mut snap_modified = false;
        let mut overlap_source_ids: HashSet<String> = HashSet::new();

        if snap_updated.portfolio_role != PortfolioRole::ReferenceSnapshot {
            snap_updated.portfolio_role = PortfolioRole::ReferenceSnapshot;
            snap_modified = true;
            changes.push(HouseholdMigrationChange {
                kind: "classify_reference_snapshot".to_string(),
                portfolio_id: snap.id.clone(),
                portfolio_name: snap.name.clone(),
                summary: format!(
                    "Classify '{}' as PortfolioRole::ReferenceSnapshot so it is never naively summed with source accounts.",
                    snap.name
                ),
                position_id: None,
                retained_value_hint: None,
            });
        }

        // Track already-claimed source position IDs so distinct lots match deterministically
        // both 1-to-1 AND across aggregated multi-account holdings (Blocker B).
        let mut claimed_source_pos: HashSet<String> = HashSet::new();
        for sp in &mut snap_positions {
            if let Some(prop) = detect_legacy_fx_cash_workaround(sp, &snap.id, &snap.name) {
                changes.push(HouseholdMigrationChange {
                    kind: "reclassify_fx_cash".to_string(),
                    portfolio_id: snap.id.clone(),
                    portfolio_name: snap.name.clone(),
                    summary: format!(
                        "Reclassify legacy '{}' in '{}' -> native '{}' (Cash, {} {:.2}).",
                        prop.current_ticker,
                        snap.name,
                        prop.proposed_ticker,
                        prop.proposed_currency,
                        prop.proposed_quantity
                    ),
                    position_id: Some(sp.position_id.clone()),
                    retained_value_hint: Some(prop.proposed_quantity),
                });
                sp.ticker = prop.proposed_ticker.clone();
                sp.instrument_name = format!("{} Cash Deposit", prop.proposed_currency);
                sp.asset_class = AssetClass::Cash;
                sp.input_mode = PositionInputMode::MonetaryBalance;
                sp.currency = prop.proposed_currency.clone();
                sp.unit_multiplier = 1.0;
                sp.valuation_method = ValuationMethod::CashPar;
                sp.liquidity_tier = Some(nami_core::wealth::LiquidityTier::Immediate);
                legacy_fx_cash_proposals.push(prop);
                snap_modified = true;
            }

            // Already explicitly linked to active source account(s)?
            let already_linked = (sp
                .source_portfolio_id
                .as_deref()
                .is_some_and(|sid| source_portfolios.iter().any(|s| s.id == sid))
                || sp
                    .source_portfolio_ids
                    .iter()
                    .any(|sid| source_portfolios.iter().any(|s| s.id == *sid)))
                && sp
                    .lineage_key
                    .as_deref()
                    .is_some_and(|k| !k.trim().is_empty());
            if already_linked {
                continue;
            }

            // Pass 1: 1-to-1 match against unclaimed source catalog by position_id, lineage_key, or exact (compat, qty).
            if let Some((src_pid, src_pname, src_pos)) =
                source_catalog.iter().find(|(_, _, src_p)| {
                    !claimed_source_pos.contains(&src_p.position_id)
                        && (src_p.position_id == sp.position_id
                            || sp
                                .lineage_key
                                .as_deref()
                                .is_some_and(|lk| src_p.lineage_key.as_deref() == Some(lk))
                            || position_approx_equal(sp, src_p))
                })
            {
                claimed_source_pos.insert(src_pos.position_id.clone());
                overlap_source_ids.insert(src_pid.clone());
                duplicate_positions_detected += 1;
                let lk = src_pos
                    .lineage_key
                    .clone()
                    .unwrap_or_else(|| format!("lin:{src_pid}:{}", src_pos.position_id));
                sp.source_portfolio_id = Some(src_pid.clone());
                if !sp.source_portfolio_ids.contains(src_pid) {
                    sp.source_portfolio_ids.push(src_pid.clone());
                }
                if !sp.source_position_ids.contains(&src_pos.position_id) {
                    sp.source_position_ids.push(src_pos.position_id.clone());
                }
                sp.lineage_key = Some(lk.clone());
                snap_modified = true;

                // Ensure the source position itself also carries the same stable lineage_key
                if src_pos.lineage_key.as_deref() != Some(lk.as_str()) {
                    let entry = updated_map.entry(src_pid.clone()).or_insert_with(|| {
                        (*source_portfolios.iter().find(|s| s.id == *src_pid).unwrap()).clone()
                    });
                    if entry.positions.is_empty() {
                        entry.positions = effective_positions_for_portfolio(entry);
                    }
                    if let Some(target_p) = entry
                        .positions
                        .iter_mut()
                        .find(|p| p.position_id == src_pos.position_id)
                    {
                        target_p.lineage_key = Some(lk.clone());
                    }
                    entry.updated_at = Some(Utc::now());
                }

                changes.push(HouseholdMigrationChange {
                    kind: "link_position_lineage".to_string(),
                    portfolio_id: snap.id.clone(),
                    portfolio_name: snap.name.clone(),
                    summary: format!(
                        "Link '{}' ({:.4}) in '{}' to source '{}' ({}) via lineage_key '{}'.",
                        sp.ticker, sp.quantity, snap.name, src_pname, src_pid, lk
                    ),
                    position_id: Some(sp.position_id.clone()),
                    retained_value_hint: None,
                });
                continue;
            }

            // Pass 2: Cross-account aggregated match (same instrument identity, currency, unit basis,
            // and compatible date). Never silently merge unrelated instruments by ticker.
            let compat_cands: Vec<(usize, f64)> = source_catalog
                .iter()
                .enumerate()
                .filter(|(_, (_, _, src_p))| {
                    !claimed_source_pos.contains(&src_p.position_id)
                        && position_compat_match(sp, src_p)
                })
                .map(|(idx, (_, _, src_p))| (idx, src_p.quantity))
                .collect();

            if let Some(matched_idxs) = find_exact_qty_subset(sp.quantity, &compat_cands) {
                let mut matched_pids: Vec<String> = Vec::new();
                let mut matched_pos_ids: Vec<String> = Vec::new();
                let mut matched_parts: Vec<String> = Vec::new();
                for &idx in &matched_idxs {
                    let (src_pid, src_pname, src_pos) = &source_catalog[idx];
                    claimed_source_pos.insert(src_pos.position_id.clone());
                    overlap_source_ids.insert(src_pid.clone());
                    if !matched_pids.contains(src_pid) {
                        matched_pids.push(src_pid.clone());
                    }
                    matched_pos_ids.push(src_pos.position_id.clone());
                    matched_parts.push(format!("{src_pname} ({:.4})", src_pos.quantity));
                }
                duplicate_positions_detected += 1;
                let lk = sp.lineage_key.clone().unwrap_or_else(|| {
                    format!(
                        "lin:agg:{}:{}",
                        position_match_symbol(sp).to_ascii_lowercase(),
                        sp.position_id
                    )
                });
                sp.source_portfolio_id = matched_pids.first().cloned();
                sp.source_portfolio_ids = matched_pids.clone();
                sp.source_position_ids = matched_pos_ids.clone();
                sp.lineage_key = Some(lk.clone());
                snap_modified = true;

                changes.push(HouseholdMigrationChange {
                    kind: "link_aggregated_position_lineage".to_string(),
                    portfolio_id: snap.id.clone(),
                    portfolio_name: snap.name.clone(),
                    summary: format!(
                        "Link aggregated '{}' ({:.4}) in '{}' across {} source lot(s): {} via lineage_key '{}'.",
                        sp.ticker,
                        sp.quantity,
                        snap.name,
                        matched_pos_ids.len(),
                        matched_parts.join(" + "),
                        lk
                    ),
                    position_id: Some(sp.position_id.clone()),
                    retained_value_hint: None,
                });
            } else if !compat_cands.is_empty() {
                // Ambiguous partial overlap (symbol/currency matches source accounts, but quantities do
                // NOT reconcile): require explicit operator review rather than silently misclassifying
                // the full gross balance as unique or discarding it.
                let source_sum: f64 = compat_cands.iter().map(|(_, q)| *q).sum();
                let delta = sp.quantity - source_sum;
                let note = HouseholdMigrationChange {
                    kind: "uncertain_quantity_mismatch".to_string(),
                    portfolio_id: snap.id.clone(),
                    portfolio_name: snap.name.clone(),
                    summary: format!(
                        "Review required: '{}' in '{}' has {:.4} units vs aggregated source total {:.4} across {} account lot(s) (delta {:+.4}); not auto-extracted.",
                        sp.ticker,
                        snap.name,
                        sp.quantity,
                        source_sum,
                        compat_cands.len(),
                        delta
                    ),
                    position_id: Some(sp.position_id.clone()),
                    retained_value_hint: sp.manual_market_value,
                };
                uncertain_rows.push(note.clone());
                conflicts.push(AggregationConflict {
                    kind: "uncertain_snapshot_quantity_mismatch".to_string(),
                    portfolio_ids: vec![snap.id.clone()],
                    portfolio_names: vec![snap.name.clone()],
                    ticker: Some(sp.ticker.clone()),
                    detail: note.summary,
                    unique_retained_value_hint: None,
                    recommended_action: "Verify lot quantities and valuation dates across accounts before applying migration.".to_string(),
                });
            } else {
                // Truly unique snapshot-only balance (e.g. standalone JPY cash deposit) — preserve it!
                unique_snapshot_positions_preserved += 1;
                let lk = sp
                    .lineage_key
                    .clone()
                    .unwrap_or_else(|| format!("lin:unique:{}:{}", snap.id, sp.position_id));
                sp.lineage_key = Some(lk.clone());
                let mut extracted = sp.clone();
                extracted.position_id = format!("pos_standalone_{}", sp.position_id);
                extracted.source_portfolio_id = None;
                extracted.source_portfolio_ids.clear();
                extracted.source_position_ids.clear();
                extracted.lineage_key = Some(lk.clone());
                extracted.updated_at = Utc::now();
                let val_hint = extracted.manual_market_value.or_else(|| {
                    if extracted.input_mode == PositionInputMode::MonetaryBalance
                        || extracted.asset_class.is_cash_like()
                    {
                        Some(extracted.quantity)
                    } else {
                        extracted
                            .manual_price
                            .map(|px| extracted.quantity * px * extracted.unit_multiplier)
                    }
                });
                extracted_unique_positions.push((snap.id.clone(), extracted));
                snap_modified = true;
                changes.push(HouseholdMigrationChange {
                    kind: "extract_unique_snapshot_balance".to_string(),
                    portfolio_id: snap.id.clone(),
                    portfolio_name: snap.name.clone(),
                    summary: format!(
                        "Preserve unique snapshot balance '{}' ({:.2} {}) into dedicated 'Standalone Cash & Balances' source account with shared lineage '{}' so adding/removing '{}' never duplicates or drops it.",
                        sp.ticker, sp.quantity, sp.currency, lk, snap.name
                    ),
                    position_id: Some(sp.position_id.clone()),
                    retained_value_hint: val_hint,
                });
            }
        }

        if !overlap_source_ids.is_empty() {
            let mut pids = vec![snap.id.clone()];
            let mut pnames = vec![snap.name.clone()];
            for sid in &overlap_source_ids {
                pids.push(sid.clone());
                if let Some(sp) = source_portfolios.iter().find(|s| s.id == *sid) {
                    pnames.push(sp.name.clone());
                }
            }
            conflicts.push(AggregationConflict {
                kind: "snapshot_overlap_resolved_in_plan".to_string(),
                portfolio_ids: pids,
                portfolio_names: pnames,
                ticker: None,
                detail: format!(
                    "Snapshot '{}' overlaps {} source account(s) ({} duplicate position(s), {} unique balance(s) preserved).",
                    snap.name,
                    overlap_source_ids.len(),
                    duplicate_positions_detected,
                    unique_snapshot_positions_preserved
                ),
                unique_retained_value_hint: estimate_unique_snapshot_value_hint(
                    snap,
                    &source_portfolios,
                ),
                recommended_action: "Apply migration to persist source/snapshot roles, lineage keys, and unique standalone cash cleanly.".to_string(),
            });
        }

        if snap_modified {
            snap_updated.positions = snap_positions;
            sync_legacy_maps_from_positions(&mut snap_updated);
            snap_updated.updated_at = Some(Utc::now());
            updated_map.insert(snap_updated.id.clone(), snap_updated);
        }
    }

    // Estimate before/after MTM NAV reconciliation in the household's primary reporting currency
    // so dry-run previews show exact source NAV + unique snapshot cash = reconciled NAV vs naive total.
    let rep_ccy = source_portfolios
        .iter()
        .chain(snapshot_portfolios.iter())
        .find_map(|p| p.reporting_currency.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "USD".to_string());
    let custom_insts = state.store.list_instruments().await.unwrap_or_default();
    let preview_as_of = latest_market_date();
    let mk_opts = |label: &str| MtmOptions {
        reporting_currency: rep_ccy.clone(),
        as_of_date: preview_as_of,
        scope_label: label.to_string(),
        scope_kind: "migration_preview".to_string(),
        include_proxies: true,
        hypothetical_nav_reporting: None,
        manual_fx_usd_per_unit: HashMap::new(),
        requested_as_of_date: None,
        holdings_basis: None,
        holdings_snapshot_id: None,
        holdings_as_of_date: None,
        curated_snapshot_as_of: None,
        valuation_unresolved: false,
        aggregation_conflicts: Vec::new(),
    };
    let source_items: Vec<PositionContext> = source_catalog
        .iter()
        .map(|(pid, pname, pos)| PositionContext {
            portfolio_id: pid.clone(),
            portfolio_name: pname.clone(),
            portfolio_tags: Vec::new(),
            position: pos.clone(),
            lineage_note: None,
            units_recorded_on: None,
        })
        .collect();
    let unique_items: Vec<PositionContext> = extracted_unique_positions
        .iter()
        .map(|(spid, pos)| PositionContext {
            portfolio_id: spid.clone(),
            portfolio_name: "Standalone Cash & Balances".to_string(),
            portfolio_tags: Vec::new(),
            position: pos.clone(),
            lineage_note: None,
            units_recorded_on: None,
        })
        .collect();
    let mut naive_items = source_items.clone();
    for snap in &snapshot_portfolios {
        for pos in effective_positions_for_portfolio(snap) {
            naive_items.push(PositionContext {
                portfolio_id: snap.id.clone(),
                portfolio_name: snap.name.clone(),
                portfolio_tags: snap.tags.clone(),
                position: pos,
                lineage_note: None,
                units_recorded_on: None,
            });
        }
    }
    let source_nav_reporting = if source_items.is_empty() {
        None
    } else {
        evaluate_positions_mtm(
            &source_items,
            &custom_insts,
            &[],
            state.deps.market.as_ref(),
            &mk_opts("Sources"),
        )
        .await
        .ok()
        .map(|v| v.nav)
    };
    let unique_snapshot_nav_reporting = if unique_items.is_empty() {
        Some(0.0)
    } else {
        evaluate_positions_mtm(
            &unique_items,
            &custom_insts,
            &[],
            state.deps.market.as_ref(),
            &mk_opts("Unique Snapshot Balances"),
        )
        .await
        .ok()
        .map(|v| v.nav)
    };
    let before_naive_nav_reporting = if naive_items.is_empty() {
        None
    } else {
        evaluate_positions_mtm(
            &naive_items,
            &custom_insts,
            &[],
            state.deps.market.as_ref(),
            &mk_opts("Naive Combined"),
        )
        .await
        .ok()
        .map(|v| v.nav)
    };
    let after_reconciled_nav_reporting = match (source_nav_reporting, unique_snapshot_nav_reporting)
    {
        (Some(s), Some(u)) => Some(s + u),
        (Some(s), None) => Some(s),
        _ => None,
    };

    let (sum_of_rounded_components_reporting, display_rounding_residual, display_rounding_note) =
        match (
            source_nav_reporting,
            unique_snapshot_nav_reporting,
            after_reconciled_nav_reporting,
        ) {
            (Some(s), Some(u), Some(tot)) => {
                let scale = if rep_ccy == "JPY" { 1.0 } else { 100.0 };
                let s_disp = (s * scale).round() / scale;
                let u_disp = (u * scale).round() / scale;
                let tot_disp = (tot * scale).round() / scale;
                let sum_disp = ((s_disp + u_disp) * scale).round() / scale;
                let resid = ((tot_disp - sum_disp) * scale).round() / scale;
                let note = if resid.abs() > 1e-9 {
                    Some(format!(
                        "Full-precision sum ({tot_disp:.2} {rep_ccy}) differs from sum of displayed rounded components ({s_disp:.2} + {u_disp:.2} = {sum_disp:.2} {rep_ccy}) by {resid:+.2} {rep_ccy} due to sub-cent display rounding."
                    ))
                } else {
                    None
                };
                (Some(sum_disp), Some(resid), note)
            }
            _ => (None, None, None),
        };

    let already_clean = changes.is_empty() && uncertain_rows.is_empty();
    let report = HouseholdMigrationReport {
        dry_run: true,
        backup_id: None,
        source_portfolio_ids: source_portfolios.iter().map(|p| p.id.clone()).collect(),
        snapshot_portfolio_ids: snapshot_portfolios.iter().map(|p| p.id.clone()).collect(),
        duplicate_positions_detected,
        unique_snapshot_positions_preserved,
        legacy_fx_cash_proposals,
        conflicts,
        changes,
        already_clean,
        before_naive_nav_reporting,
        source_nav_reporting,
        unique_snapshot_nav_reporting,
        after_reconciled_nav_reporting,
        reporting_currency: Some(rep_ccy),
        uncertain_rows,
        sum_of_rounded_components_reporting,
        display_rounding_residual,
        display_rounding_note,
    };

    Ok(PlannedHouseholdMigration {
        report,
        updated_portfolios: updated_map.into_values().collect(),
        extracted_unique_positions,
    })
}

/// Non-destructive household migration preview (zero mutations).
pub async fn preview_household_migration(
    state: &AppState,
) -> std::result::Result<HouseholdMigrationReport, ApiError> {
    Ok(plan_household_migration(state).await?.report)
}

/// Apply household migration with a durable reversible backup; strictly idempotent when already clean.
pub async fn apply_household_migration(
    state: &AppState,
    ctx: Option<&RequestContext>,
) -> std::result::Result<HouseholdMigrationReport, ApiError> {
    let mut plan = plan_household_migration(state).await?;
    if plan.report.already_clean {
        plan.report.dry_run = false;
        return Ok(plan.report);
    }

    let now = Utc::now();
    let backup_id = format!("hhmig_{}", now.timestamp_millis());
    let all_before = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    let affected_ids: HashSet<String> = plan
        .updated_portfolios
        .iter()
        .map(|p| p.id.clone())
        .collect();
    let original_portfolios: Vec<SavedPortfolioRecord> = all_before
        .into_iter()
        .filter(|p| affected_ids.contains(&p.id))
        .collect();

    let mut created_portfolio_ids: Vec<String> = Vec::new();

    // Create dedicated source account for unique snapshot-only balances (e.g. 100,000 JPY cash)
    // and link the snapshot copies' `source_portfolio_id` back to it!
    if !plan.extracted_unique_positions.is_empty() {
        let extracted_positions: Vec<PositionRecord> = plan
            .extracted_unique_positions
            .iter()
            .map(|(_, p)| p.clone())
            .collect();
        let default_ccy = extracted_positions
            .first()
            .map(|p| p.currency.clone())
            .unwrap_or_else(|| "JPY".to_string());
        let mut standalone_pf = SavedPortfolioRecord {
            id: String::new(),
            name: "Standalone Cash & Balances".to_string(),
            description: "Unique balances extracted non-destructively from legacy reference snapshot during household migration.".to_string(),
            created_at: now,
            updated_at: Some(now),
            created_by: "admin".to_string(),
            owner_label: extracted_positions.first().and_then(|p| p.owner_label.clone()),
            holdings_mode: PortfolioHoldingsMode::Shares,
            holdings: IndexMap::new(),
            position_quantities: None,
            positions: extracted_positions,
            benchmark: None,
            default_nav: None,
            reporting_currency: Some(default_ccy),
            tags: vec!["Cash".to_string()],
            is_default: false,
            archived: false,
            account: Some("Standalone Cash".to_string()),
            brokerage: None,
            tax_wrapper: None,
            sort_order: 0,
            portfolio_role: PortfolioRole::SourceAccount,
        };
        sync_legacy_maps_from_positions(&mut standalone_pf);
        let new_pid = state
            .store
            .create_portfolio(&standalone_pf)
            .await
            .map_err(map_store_error)?;
        created_portfolio_ids.push(new_pid.clone());

        // Link the corresponding snapshot positions' `source_portfolio_id` to `new_pid`
        let extracted_lks: HashSet<String> = plan
            .extracted_unique_positions
            .iter()
            .filter_map(|(_, p)| p.lineage_key.clone())
            .collect();
        for up in &mut plan.updated_portfolios {
            for pos in &mut up.positions {
                if pos
                    .lineage_key
                    .as_deref()
                    .is_some_and(|lk| extracted_lks.contains(lk))
                {
                    pos.source_portfolio_id = Some(new_pid.clone());
                }
            }
        }
    }

    let backup = HouseholdMigrationBackup {
        backup_id: backup_id.clone(),
        created_at: now,
        original_portfolios,
        created_portfolio_ids,
    };
    state
        .store
        .save_household_migration_backup(&backup)
        .await
        .map_err(map_store_error)?;

    for up in &plan.updated_portfolios {
        state
            .store
            .update_portfolio(&up.id, up)
            .await
            .map_err(map_store_error)?;
    }

    state
        .audit(
            "household.migration.apply",
            "household",
            Some(backup_id.clone()),
            ctx,
        )
        .await;

    plan.report.dry_run = false;
    plan.report.backup_id = Some(backup_id);
    Ok(plan.report)
}

/// Revert a previously applied household migration back to its exact pre-migration state.
pub async fn revert_household_migration(
    state: &AppState,
    backup_id: &str,
    ctx: Option<&RequestContext>,
) -> std::result::Result<Value, ApiError> {
    let trimmed = backup_id.trim();
    if trimmed.is_empty() {
        return Err(ApiError::unprocessable("Missing backup_id to revert."));
    }
    let backup = state
        .store
        .get_household_migration_backup(trimmed)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Household migration backup '{trimmed}' not found."))
        })?;

    for orig in &backup.original_portfolios {
        state
            .store
            .update_portfolio(&orig.id, orig)
            .await
            .map_err(map_store_error)?;
    }
    for created_id in &backup.created_portfolio_ids {
        let _ = state.store.delete_portfolio(created_id).await;
    }

    state
        .audit(
            "household.migration.revert",
            "household",
            Some(trimmed.to_string()),
            ctx,
        )
        .await;

    Ok(json!({
        "reverted": true,
        "backup_id": trimmed,
        "restored_portfolios": backup.original_portfolios.len(),
        "deleted_created_portfolios": backup.created_portfolio_ids.len(),
    }))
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
