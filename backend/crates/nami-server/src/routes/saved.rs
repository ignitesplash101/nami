use std::collections::HashSet;

use axum::extract::{Extension, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::{
    normalize_ticker, validate_holdings, validate_nav, validate_quantities,
};
use nami_core::schemas::{
    AuditEntry, CreateShareSnapshotRequest, CreateShareSnapshotResponse, PortfolioHoldingsMode,
    PortfolioSnapshotRecord, PortfolioSnapshotRequest, PurgeRequest, PurgeResponse,
    SavePortfolioRequest, SaveScenarioRequest, SavedPortfolioRecord, SavedScenarioListItem,
    SavedScenarioRecord, SharedSnapshotRecord, SnapshotCashFlow, UpdatePortfolioRequest,
};
use nami_core::wealth::{PositionInputMode, PositionRecord};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::Deserialize;

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, map_store_error, ApiError, AppJson, AppQuery};
use crate::routes::extract_context;
use crate::state::AppState;

const SHARE_TTL_DAYS: i64 = 30;
const MAX_NAME_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 2_000;
const MAX_PORTFOLIO_TAGS: usize = 20;
const MAX_TAG_CHARS: usize = 48;
const MAX_BENCHMARK_CHARS: usize = 24;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/saved-scenarios",
            post(save_scenario).get(list_saved_scenarios),
        )
        .route(
            "/api/saved-scenarios/{scenario_id}",
            get(get_saved_scenario).delete(delete_saved_scenario),
        )
        .route(
            "/api/saved-scenarios/{scenario_id}/json",
            get(download_saved_scenario_json),
        )
        .route("/api/shared-snapshots", post(create_shared_snapshot))
        .route("/api/shared-snapshots/{share_id}", get(get_shared_snapshot))
        .route(
            "/api/portfolios",
            post(create_portfolio).get(list_saved_portfolios),
        )
        .route(
            "/api/portfolios/{portfolio_id}",
            get(get_saved_portfolio)
                .put(update_portfolio)
                .patch(update_portfolio)
                .delete(delete_portfolio),
        )
        .route(
            "/api/portfolios/{portfolio_id}/snapshots",
            post(create_portfolio_snapshot).get(list_portfolio_snapshots),
        )
        .route(
            "/api/portfolios/{portfolio_id}/snapshots/{snapshot_id}",
            get(get_portfolio_snapshot).delete(delete_portfolio_snapshot),
        )
        .route("/api/audit", get(audit_log))
        .route("/api/export", get(export_all))
        .route("/api/admin/purge", post(purge_all))
}

fn validate_record_name(name: &str) -> Result<(), ApiError> {
    let chars = name.trim().chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Name must be between 1 and {MAX_NAME_CHARS} characters."
        )));
    }
    Ok(())
}

fn normalize_optional_benchmark(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let norm = normalize_ticker(s);
    if norm.chars().count() > MAX_BENCHMARK_CHARS
        || !norm
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '^' | '-' | '='))
    {
        return Err(ApiError::unprocessable(format!(
            "Invalid benchmark ticker '{s}'."
        )));
    }
    Ok(Some(norm))
}

fn normalize_optional_currency(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let upper = s.to_ascii_uppercase();
    if !nami_data::SUPPORTED_CURRENCIES.contains(&upper.as_str()) {
        return Err(ApiError::unprocessable(format!(
            "Unsupported reporting currency '{upper}'. Supported: {}.",
            nami_data::SUPPORTED_CURRENCIES.join(", ")
        )));
    }
    Ok(Some(upper))
}

fn normalize_portfolio_tags(raw: Vec<String>) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::new();
    for tag in raw {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_TAG_CHARS {
            return Err(ApiError::unprocessable(format!(
                "Portfolio tags must be {MAX_TAG_CHARS} characters or fewer."
            )));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
        if out.len() > MAX_PORTFOLIO_TAGS {
            return Err(ApiError::unprocessable(format!(
                "Portfolios support at most {MAX_PORTFOLIO_TAGS} tags."
            )));
        }
    }
    Ok(out)
}

type ValidatedHoldingsPair = (IndexMap<String, f64>, Option<IndexMap<String, f64>>);

/// Weights mode has no place for share counts, so storing them there would save an empty book.
/// They select `shares` when no mode is sent, and are refused when `weights` is.
fn holdings_mode_for(
    requested: Option<PortfolioHoldingsMode>,
    quantities: Option<&IndexMap<String, f64>>,
    current: PortfolioHoldingsMode,
) -> Result<PortfolioHoldingsMode, ApiError> {
    let has_quantities = quantities.is_some_and(|q| !q.is_empty());
    match requested {
        Some(PortfolioHoldingsMode::Weights) if has_quantities => Err(ApiError::bad_request(
            "holdings_mode 'weights' cannot store 'position_quantities'. Use 'shares', or send 'holdings' instead.",
        )),
        None if has_quantities => Ok(PortfolioHoldingsMode::Shares),
        _ => Ok(requested.unwrap_or(current)),
    }
}

/// A share book is calculated from its share counts, so weights sent alone would be stored and
/// then ignored.
fn refuse_ignored_weights(
    mode: PortfolioHoldingsMode,
    weights: Option<&IndexMap<String, f64>>,
    quantities: Option<&IndexMap<String, f64>>,
    positions_sent: bool,
) -> Result<(), ApiError> {
    let sent = |amounts: Option<&IndexMap<String, f64>>| amounts.is_some_and(|a| !a.is_empty());
    if mode == PortfolioHoldingsMode::Shares
        && sent(weights)
        && !sent(quantities)
        && !positions_sent
    {
        return Err(ApiError::bad_request(
            "Weights have no effect on a portfolio kept in shares. Send share counts as 'position_quantities', or set holdings_mode to 'weights' to keep it in weights instead, which discards any share counts it has.",
        ));
    }
    Ok(())
}

fn validate_portfolio_holdings_for_mode(
    mode: PortfolioHoldingsMode,
    raw_holdings: &IndexMap<String, f64>,
    raw_quantities: Option<&IndexMap<String, f64>>,
) -> Result<ValidatedHoldingsPair, ApiError> {
    match mode {
        PortfolioHoldingsMode::Weights => {
            if raw_holdings.is_empty() {
                Ok((IndexMap::new(), None))
            } else {
                let (norm, errors) = validate_holdings(raw_holdings);
                if !errors.is_empty() {
                    return Err(ApiError::bad_request_errors(errors));
                }
                Ok((norm, None))
            }
        }
        PortfolioHoldingsMode::Shares => {
            let norm_qtys = match raw_quantities {
                Some(qtys) if !qtys.is_empty() => {
                    let (norm, errors) = validate_quantities(qtys);
                    if !errors.is_empty() {
                        return Err(ApiError::bad_request_errors(errors));
                    }
                    Some(norm)
                }
                _ => None,
            };
            let norm_holdings = if raw_holdings.is_empty() {
                IndexMap::new()
            } else {
                let (norm, errors) = validate_holdings(raw_holdings);
                if !errors.is_empty() {
                    return Err(ApiError::bad_request_errors(errors));
                }
                norm
            };
            Ok((norm_holdings, norm_qtys))
        }
    }
}

/// Validate and persist a new saved admin portfolio (shared by HTTP and MCP).
pub async fn create_validated_portfolio(
    state: &AppState,
    body: SavePortfolioRequest,
    ctx: Option<&RequestContext>,
) -> Result<SavedPortfolioRecord, ApiError> {
    validate_record_name(&body.name)?;
    if body.description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Description must be {MAX_DESCRIPTION_CHARS} characters or fewer."
        )));
    }
    let benchmark = normalize_optional_benchmark(body.benchmark.as_deref())?;
    let reporting_currency = normalize_optional_currency(body.reporting_currency.as_deref())?;
    let default_nav = match body.default_nav {
        Some(raw) => {
            let (nav, errs) = validate_nav(raw);
            if !errs.is_empty() {
                return Err(ApiError::unprocessable_errors(errs));
            }
            Some(nav)
        }
        None => None,
    };
    let tags = normalize_portfolio_tags(body.tags)?;
    let holdings_mode = holdings_mode_for(
        body.holdings_mode,
        body.position_quantities.as_ref(),
        PortfolioHoldingsMode::default(),
    )?;
    refuse_ignored_weights(
        holdings_mode,
        Some(&body.holdings),
        body.position_quantities.as_ref(),
        !body.positions.is_empty(),
    )?;
    let (holdings, position_quantities) = validate_portfolio_holdings_for_mode(
        holdings_mode,
        &body.holdings,
        body.position_quantities.as_ref(),
    )?;

    let now = Utc::now();
    let mut rec = SavedPortfolioRecord {
        id: "pending".to_string(),
        name: body.name.trim().to_string(),
        description: body.description.trim().to_string(),
        created_at: now,
        updated_at: Some(now),
        created_by: "admin".to_string(),
        owner_label: body
            .owner_label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        holdings_mode,
        holdings,
        position_quantities,
        positions: with_position_ids(body.positions),
        benchmark,
        default_nav,
        reporting_currency,
        tags,
        is_default: body.is_default,
        archived: body.archived,
        account: body.account,
        brokerage: body.brokerage,
        tax_wrapper: body.tax_wrapper,
        sort_order: body.sort_order,
        portfolio_role: body.portfolio_role,
    };

    // A book sent only as positions still needs the ticker maps the lists and editors read.
    if !rec.positions.is_empty()
        && rec.holdings.is_empty()
        && rec
            .position_quantities
            .as_ref()
            .is_none_or(IndexMap::is_empty)
    {
        crate::wealth_service::sync_legacy_maps_from_positions(&mut rec);
    }

    let pid = state
        .store
        .create_portfolio(&rec)
        .await
        .map_err(map_store_error)?;
    rec.id = pid.clone();

    if rec.is_default {
        clear_other_default_portfolios(state, &pid).await;
    }

    state
        .audit("portfolio.create", "portfolio", Some(pid), ctx)
        .await;
    Ok(rec)
}

/// Consolidation drops positions that share an ID, so a blank one must never be stored.
fn with_position_ids(mut positions: Vec<PositionRecord>) -> Vec<PositionRecord> {
    for position in positions
        .iter_mut()
        .filter(|p| p.position_id.trim().is_empty())
    {
        position.position_id = crate::wealth_service::new_position_id();
    }
    positions
}

/// Apply an edited ticker map to stored positions, which every engine reads first.
/// Lots keep their account, cost and tags; positions the map never listed are left alone.
fn positions_with_amounts(
    existing: &SavedPortfolioRecord,
    mode: PortfolioHoldingsMode,
    holdings: &IndexMap<String, f64>,
    quantities: &Option<IndexMap<String, f64>>,
) -> Result<Vec<PositionRecord>, ApiError> {
    let weights = mode == PortfolioHoldingsMode::Weights;
    let stored_as_weights = existing
        .positions
        .iter()
        .all(|p| p.input_mode == PositionInputMode::Weight);
    if weights != stored_as_weights {
        return Err(ApiError::unprocessable(format!(
            "This portfolio stores {} detailed positions in {}. Save the {} version as a new portfolio, or send 'positions'.",
            existing.positions.len(),
            if weights { "shares" } else { "weights" },
            mode.as_str()
        )));
    }
    let empty = IndexMap::new();
    let (sent, listed) = if weights {
        (holdings, Some(&existing.holdings))
    } else {
        (
            quantities.as_ref().unwrap_or(&empty),
            existing.position_quantities.as_ref(),
        )
    };
    let key_of = |p: &PositionRecord| {
        let name = if p.ticker.trim().is_empty() {
            &p.instrument_name
        } else {
            &p.ticker
        };
        name.trim().to_uppercase()
    };
    let sent: IndexMap<String, f64> = sent.iter().map(|(k, &v)| (k.to_uppercase(), v)).collect();
    let listed: HashSet<String> = listed
        .map(|m| m.keys().map(|k| k.to_uppercase()).collect())
        .unwrap_or_default();

    let mut positions = existing.positions.clone();
    positions.retain(|p| {
        let key = key_of(p);
        sent.contains_key(&key) || !listed.contains(&key)
    });
    for (key, &amount) in &sent {
        let lots: Vec<usize> = (0..positions.len())
            .filter(|&at| &key_of(&positions[at]) == key)
            .collect();
        let held: f64 = lots.iter().map(|&at| positions[at].quantity).sum();
        match lots.first() {
            None => positions.push(PositionRecord::from_legacy_entry(
                &existing.id,
                key,
                amount,
                mode,
                existing.owner_label.as_deref(),
                existing.account.as_deref().or(Some(existing.name.as_str())),
                Utc::now(),
            )),
            Some(_) if (held - amount).abs() <= 1e-12 => {}
            Some(_) if held.abs() > 1e-12 => {
                for at in lots {
                    positions[at].quantity *= amount / held;
                    positions[at].updated_at = Utc::now();
                }
            }
            Some(&at) => {
                positions[at].quantity = amount;
                positions[at].updated_at = Utc::now();
            }
        }
    }
    Ok(positions)
}

/// Validate and apply a partial or full update to an existing admin portfolio (shared by HTTP and MCP).
pub async fn update_validated_portfolio(
    state: &AppState,
    portfolio_id: &str,
    body: UpdatePortfolioRequest,
    ctx: Option<&RequestContext>,
) -> Result<SavedPortfolioRecord, ApiError> {
    let existing = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Portfolio {portfolio_id} not found.")))?;

    let name = match body.name {
        Some(n) => {
            validate_record_name(&n)?;
            n.trim().to_string()
        }
        None => existing.name.clone(),
    };
    let description = match body.description {
        Some(d) => {
            if d.chars().count() > MAX_DESCRIPTION_CHARS {
                return Err(ApiError::unprocessable(format!(
                    "Description must be {MAX_DESCRIPTION_CHARS} characters or fewer."
                )));
            }
            d.trim().to_string()
        }
        None => existing.description.clone(),
    };
    let owner_label = match body.owner_label {
        Some(opt) => opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        None => existing.owner_label.clone(),
    };
    let benchmark = match body.benchmark {
        Some(opt) => normalize_optional_benchmark(opt.as_deref())?,
        None => existing.benchmark.clone(),
    };
    let reporting_currency = match body.reporting_currency {
        Some(opt) => normalize_optional_currency(opt.as_deref())?,
        None => existing.reporting_currency.clone(),
    };
    let default_nav = match body.default_nav {
        Some(Some(raw)) => {
            let (nav, errs) = validate_nav(raw);
            if !errs.is_empty() {
                return Err(ApiError::unprocessable_errors(errs));
            }
            Some(nav)
        }
        Some(None) => None,
        None => existing.default_nav,
    };
    let tags = match body.tags {
        Some(t) => normalize_portfolio_tags(t)?,
        None => existing.tags.clone(),
    };
    let holdings_mode = holdings_mode_for(
        body.holdings_mode,
        body.position_quantities.as_ref().and_then(Option::as_ref),
        existing.holdings_mode,
    )?;
    let positions_sent = body.positions.as_ref().is_some_and(|p| !p.is_empty());
    refuse_ignored_weights(
        holdings_mode,
        body.holdings.as_ref(),
        body.position_quantities.as_ref().and_then(Option::as_ref),
        positions_sent,
    )?;
    let loses_quantities = holdings_mode == PortfolioHoldingsMode::Weights
        && existing.holdings_mode == PortfolioHoldingsMode::Shares
        && existing
            .position_quantities
            .as_ref()
            .is_some_and(|q| !q.is_empty());
    if loses_quantities
        && body.holdings.is_none()
        && body.position_quantities.is_none()
        && !positions_sent
    {
        return Err(ApiError::bad_request(
            "This portfolio stores share counts. Send 'holdings' with the weights to switch it to weights.",
        ));
    }
    let amounts_sent = body.holdings.as_ref().is_some_and(|h| !h.is_empty())
        || matches!(&body.position_quantities, Some(Some(q)) if !q.is_empty());
    let raw_holdings = body.holdings.unwrap_or_else(|| existing.holdings.clone());
    let raw_quantities = match body.position_quantities {
        Some(opt) => opt,
        None => existing.position_quantities.clone(),
    };
    let (holdings, position_quantities) = validate_portfolio_holdings_for_mode(
        holdings_mode,
        &raw_holdings,
        raw_quantities.as_ref(),
    )?;
    let is_default = body.is_default.unwrap_or(existing.is_default);
    let positions = match body.positions {
        Some(p) => with_position_ids(p),
        None if amounts_sent && !existing.positions.is_empty() => {
            positions_with_amounts(&existing, holdings_mode, &holdings, &position_quantities)?
        }
        None => existing.positions.clone(),
    };
    let archived = body.archived.unwrap_or(existing.archived);
    let account = match body.account {
        Some(opt) => opt,
        None => existing.account,
    };
    let brokerage = match body.brokerage {
        Some(opt) => opt,
        None => existing.brokerage,
    };
    let tax_wrapper = match body.tax_wrapper {
        Some(opt) => opt,
        None => existing.tax_wrapper,
    };
    let sort_order = body.sort_order.unwrap_or(existing.sort_order);
    let portfolio_role = body.portfolio_role.unwrap_or(existing.portfolio_role);

    let mut updated = SavedPortfolioRecord {
        id: existing.id.clone(),
        name,
        description,
        created_at: existing.created_at,
        updated_at: Some(Utc::now()),
        created_by: existing.created_by,
        owner_label,
        holdings_mode,
        holdings,
        position_quantities,
        positions,
        benchmark,
        default_nav,
        reporting_currency,
        tags,
        is_default,
        archived,
        account,
        brokerage,
        tax_wrapper,
        sort_order,
        portfolio_role,
    };
    // As on create: the MCP stress and profile tools and the lists read the ticker maps.
    if positions_sent && !amounts_sent {
        crate::wealth_service::sync_legacy_maps_from_positions(&mut updated);
    }

    state
        .store
        .update_portfolio(portfolio_id, &updated)
        .await
        .map_err(map_store_error)?;

    if updated.is_default {
        clear_other_default_portfolios(state, portfolio_id).await;
    }

    state
        .audit(
            "portfolio.update",
            "portfolio",
            Some(portfolio_id.to_string()),
            ctx,
        )
        .await;
    Ok(updated)
}

async fn clear_other_default_portfolios(state: &AppState, keep_id: &str) {
    if let Ok(all) = state.store.list_portfolios().await {
        for mut pf in all {
            if pf.id != keep_id && pf.is_default {
                pf.is_default = false;
                let _ = state.store.update_portfolio(&pf.id, &pf).await;
            }
        }
    }
}

fn generate_share_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `POST /api/saved-scenarios` — admin-only inline persistence of a scenario run.
pub async fn save_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<SaveScenarioRequest>,
) -> Result<Json<SavedScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Saving scenarios")?;
    validate_record_name(&body.name)?;

    let mut full = SavedScenarioRecord {
        id: "pending".to_string(),
        name: body.name,
        tags: body.tags,
        notes: body.notes,
        created_at: Utc::now(),
        created_by: "admin".to_string(),
        owner_label: body.owner_label,
        scenario_text: body.result.scenario_text.clone(),
        portfolio_snapshot_ref: body.portfolio_snapshot_ref,
        portfolio_holdings: body.result.portfolio_holdings.clone(),
        portfolio_key: body.result.portfolio_key.clone(),
        portfolio_name: body.result.portfolio_name.clone(),
        analog_events_snapshot: body.analog_events_snapshot,
        result: body.result,
        reproducibility: body.reproducibility,
    };

    let record_id = state
        .store
        .save_scenario(&full)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "scenario.save",
            "scenario",
            Some(record_id.clone()),
            Some(&ctx),
        )
        .await;

    full.id = record_id;
    Ok(Json(full))
}

fn default_saved_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
pub struct ListSavedScenariosQuery {
    pub tag: Option<String>,
    #[serde(default = "default_saved_limit")]
    pub limit: i64,
}

/// `GET /api/saved-scenarios` — admin-only list of saved scenarios with optional tag filter.
pub async fn list_saved_scenarios(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(query): AppQuery<ListSavedScenariosQuery>,
) -> Result<Json<Vec<SavedScenarioListItem>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing saved scenarios")?;
    if !(1..=200).contains(&query.limit) {
        return Err(ApiError::bad_request("limit must be in [1, 200]."));
    }

    let items = state
        .store
        .list_scenarios(query.tag.as_deref(), query.limit as usize)
        .await
        .map_err(map_store_error)?;
    Ok(Json(items))
}

/// `GET /api/saved-scenarios/{scenario_id}` — admin-only full saved scenario record.
pub async fn get_saved_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<Json<SavedScenarioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading saved scenarios")?;

    let rec = state
        .store
        .get_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found(format!(
            "Saved scenario {scenario_id} not found."
        )));
    };
    Ok(Json(record))
}

/// `GET /api/saved-scenarios/{scenario_id}/json` — admin-only downloadable JSON attachment.
pub async fn download_saved_scenario_json(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Downloading saved scenarios")?;

    let rec = state
        .store
        .get_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found(format!(
            "Saved scenario {scenario_id} not found."
        )));
    };

    let body = serde_json::to_string_pretty(&record)
        .map_err(|e| ApiError::internal(format!("Failed to serialize scenario JSON: {e}")))?;
    let safe_name: String = record
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let disposition =
        format!("attachment; filename=\"nami-scenario-{safe_name}-{scenario_id}.json\"");

    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(header_val) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(CONTENT_DISPOSITION, header_val);
    }
    Ok(response)
}

/// `DELETE /api/saved-scenarios/{scenario_id}` — admin-only delete returning `204 No Content`.
pub async fn delete_saved_scenario(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(scenario_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting saved scenarios")?;

    state
        .store
        .delete_scenario(&scenario_id)
        .await
        .map_err(map_store_error)?;
    state
        .audit("scenario.delete", "scenario", Some(scenario_id), Some(&ctx))
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/shared-snapshots` — admin-only creation of a 30-day read-only public share link.
pub async fn create_shared_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<CreateShareSnapshotRequest>,
) -> Result<Json<CreateShareSnapshotResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating read-only share links")?;
    validate_record_name(&body.name)?;

    let now = Utc::now();
    let expires_at = now + Duration::days(SHARE_TTL_DAYS);
    let share_id = generate_share_id();

    let record = SharedSnapshotRecord {
        share_id: share_id.clone(),
        name: body.name,
        created_at: now,
        expires_at,
        disclaimer: DISCLAIMER_SHORT.to_string(),
        result: body.result,
        analog_events_snapshot: body.analog_events_snapshot,
        reproducibility: body.reproducibility,
    };

    state
        .store
        .save_shared_snapshot(&record)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "share.create",
            "shared_snapshot",
            Some(share_id.clone()),
            Some(&ctx),
        )
        .await;

    Ok(Json(CreateShareSnapshotResponse {
        share_id,
        expires_at,
    }))
}

/// `GET /api/shared-snapshots/{share_id}` — public read-only fetch by capability token.
pub async fn get_shared_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(share_id): Path<String>,
) -> Result<Json<SharedSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    let _ = state.access_mode(&headers, Some(&ctx));

    if share_id.is_empty() || share_id.len() > 64 {
        return Err(ApiError::not_found("Shared snapshot not found."));
    }

    let rec = state
        .store
        .get_shared_snapshot(&share_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = rec else {
        return Err(ApiError::not_found("Shared snapshot not found or expired."));
    };
    Ok(Json(record))
}

/// `POST /api/portfolios` — admin-only create named portfolio (weights or shares MTM).
pub async fn create_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<SavePortfolioRequest>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating portfolios")?;
    let rec = create_validated_portfolio(&state, body, Some(&ctx)).await?;
    Ok(Json(rec))
}

/// `GET /api/portfolios` — admin-only list of named portfolios.
pub async fn list_saved_portfolios(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Json<Vec<SavedPortfolioRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing saved portfolios")?;

    let portfolios = state
        .store
        .list_portfolios()
        .await
        .map_err(map_store_error)?;
    Ok(Json(portfolios))
}

/// `GET /api/portfolios/{portfolio_id}` — admin-only single portfolio read.
pub async fn get_saved_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading saved portfolios")?;

    let rec = state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Portfolio {portfolio_id} not found.")))?;
    Ok(Json(rec))
}

/// `PUT/PATCH /api/portfolios/{portfolio_id}` — admin-only portfolio update.
pub async fn update_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
    AppJson(body): AppJson<UpdatePortfolioRequest>,
) -> Result<Json<SavedPortfolioRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Updating portfolios")?;
    let updated = update_validated_portfolio(&state, &portfolio_id, body, Some(&ctx)).await?;
    Ok(Json(updated))
}

/// `DELETE /api/portfolios/{portfolio_id}` — admin-only portfolio delete (cascades snapshots).
pub async fn delete_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting portfolios")?;

    if state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?
        .is_none()
    {
        return Err(ApiError::not_found(format!(
            "Portfolio {portfolio_id} not found."
        )));
    }

    let _ = state
        .store
        .delete_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "portfolio.delete",
            "portfolio",
            Some(portfolio_id),
            Some(&ctx),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Validate and persist a dated holdings snapshot for an admin portfolio (shared by HTTP and MCP).
pub async fn create_validated_snapshot(
    state: &AppState,
    portfolio_id: &str,
    body: PortfolioSnapshotRequest,
    ctx: Option<&RequestContext>,
) -> Result<PortfolioSnapshotRecord, ApiError> {
    let existing_pf = state
        .store
        .get_portfolio(portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Portfolio {portfolio_id} not found.")))?;

    let today_effective = latest_market_date();
    if body.as_of_date > today_effective {
        return Err(ApiError::unprocessable(format!(
            "Snapshot as_of_date {} is in the future relative to the latest NYSE close ({}).",
            body.as_of_date.format("%Y-%m-%d"),
            today_effective.format("%Y-%m-%d"),
        )));
    }

    let has_share_or_pos_data = !body.positions.is_empty()
        || body
            .position_quantities
            .as_ref()
            .is_some_and(|q| !q.is_empty())
        || body.holdings_mode == PortfolioHoldingsMode::Shares;

    let mut holdings = IndexMap::new();
    let mut holdings_mode = body.holdings_mode;
    let mut position_quantities = body.position_quantities.clone();
    let mut positions = body.positions.clone();
    let mut reporting_currency = body
        .reporting_currency
        .clone()
        .or_else(|| existing_pf.reporting_currency.clone());
    let mut nav = body.nav;
    let mut gross_assets = body.gross_assets;
    let mut total_liabilities = body.total_liabilities;
    let mut mark_prices = body.mark_prices.clone();
    let mut fx_rates = body.fx_rates.clone();
    let mut valuation_manifest = None;
    let mut effective_pricing_date = body.effective_pricing_date.clone();
    let mut effective_fx_date = body.effective_fx_date.clone();
    let mut pricing_complete: Option<bool> = None;
    let mut missing_price_tickers: Vec<String> = Vec::new();
    let mut used_current_fallback = false;
    let mut corporate_action_basis = body.corporate_action_basis.clone();

    for cf in &body.cash_flows {
        if !cf.amount.is_finite() || cf.amount < 0.0 {
            return Err(ApiError::bad_request(format!(
                "Invalid cash flow amount {} on {} (must be finite and >= 0).",
                cf.amount, cf.date
            )));
        }
        let kind_norm = cf.kind.trim().to_ascii_lowercase();
        if !matches!(
            kind_norm.as_str(),
            "deposit" | "withdrawal" | "dividend" | "interest" | "fee" | "tax" | "transfer"
        ) {
            return Err(ApiError::bad_request(format!(
                "Unsupported cash flow kind '{}'. Valid: deposit, withdrawal, dividend, interest, fee, tax, transfer.",
                cf.kind
            )));
        }
    }

    if let Some(basis) = corporate_action_basis.as_deref() {
        const BASES: [&str; 3] = [
            "split_adjusted_current",
            nami_data::UNADJUSTED_AS_OF_DATE,
            "unspecified",
        ];
        // Names an earlier web form sent.
        const LEGACY: [&str; 3] = [
            "unadjusted_raw_units",
            "split_adjusted",
            "total_return_adjusted",
        ];
        if !BASES.contains(&basis) && !LEGACY.contains(&basis) {
            return Err(ApiError::bad_request(format!(
                "Unsupported corporate_action_basis '{basis}'. Valid: {}.",
                BASES.join(", ")
            )));
        }
    }

    check_same_date_snapshots(state, portfolio_id, &body).await?;

    if has_share_or_pos_data {
        holdings_mode = PortfolioHoldingsMode::Shares;
        // A plain list of the book's own quantities says nothing about hand-valued assets, cash or
        // loans, so it stands for the current holdings themselves.
        let is_current_book = position_quantities.as_ref().is_none_or(|sent| {
            sent.is_empty()
                || existing_pf
                    .position_quantities
                    .as_ref()
                    .is_some_and(|held| same_quantities(sent, held))
        });
        if positions.is_empty() && is_current_book {
            positions = existing_pf.positions.clone();
            position_quantities = existing_pf.position_quantities.clone();
            used_current_fallback = true;
        }
        if positions.is_empty() && position_quantities.as_ref().is_none_or(|q| q.is_empty()) {
            return Err(ApiError::bad_request(
                "Share-based snapshot requires non-empty positions or position_quantities.",
            ));
        }
        if let Some(ref qtys) = position_quantities {
            let (valid_qtys, qty_errs) = validate_quantities(qtys);
            if !qty_errs.is_empty() {
                return Err(ApiError::bad_request_errors(qty_errs));
            }
            position_quantities = Some(valid_qtys);
        }
        if used_current_fallback
            && body.corporate_action_basis.as_deref() == Some(nami_data::UNADJUSTED_AS_OF_DATE)
            && body.as_of_date < today_effective
        {
            return Err(ApiError::bad_request(format!(
                "corporate_action_basis '{}' needs the quantities held on {}; the portfolio's current units were not counted on that date.",
                nami_data::UNADJUSTED_AS_OF_DATE,
                body.as_of_date
            )));
        }
        corporate_action_basis.get_or_insert_with(|| {
            // Units typed in for a past date may be counted either way, so say so.
            let counted_today = used_current_fallback || body.as_of_date >= today_effective;
            if counted_today {
                "split_adjusted_current"
            } else {
                "unspecified"
            }
            .to_string()
        });
        let needs_mtm = nav.is_none()
            || mark_prices.is_none()
            || fx_rates.is_none()
            || body.holdings.is_empty();
        if needs_mtm {
            let effective_rep_ccy = reporting_currency
                .clone()
                .or_else(|| existing_pf.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string());
            let mut valued: Vec<nami_core::wealth::PositionRecord> = if !positions.is_empty() {
                positions.clone()
            } else {
                position_quantities
                    .iter()
                    .flatten()
                    .map(|(tk, &qty)| {
                        nami_core::wealth::PositionRecord::from_legacy_entry(
                            portfolio_id,
                            tk,
                            qty,
                            PortfolioHoldingsMode::Shares,
                            existing_pf.owner_label.as_deref(),
                            None,
                            existing_pf.updated_at.unwrap_or(existing_pf.created_at),
                        )
                    })
                    .collect()
            };
            let recorded_units: Vec<f64> = valued.iter().map(|p| p.quantity).collect();
            let mut split_notes = Vec::new();
            let counted_as_of_date =
                corporate_action_basis.as_deref() == Some(nami_data::UNADJUSTED_AS_OF_DATE);
            if counted_as_of_date {
                split_notes = nami_data::restate_for_splits(
                    &mut valued,
                    body.as_of_date,
                    state.deps.market.as_ref(),
                )
                .await
                .map_err(map_free_engine_error)?;
            }
            let split_factor_by_ticker: std::collections::HashMap<String, f64> = valued
                .iter()
                .zip(&recorded_units)
                .filter(|(_, recorded)| **recorded != 0.0)
                .map(|(p, recorded)| (p.ticker.to_ascii_uppercase(), p.quantity / recorded))
                .collect();
            let basis_unstated = !corporate_action_basis
                .as_deref()
                .is_some_and(|b| b.starts_with("split_adjusted") || b == "total_return_adjusted");
            let snap_items: Vec<nami_data::valuation::PositionContext> = valued
                .into_iter()
                .map(|position| nami_data::valuation::PositionContext {
                    portfolio_id: portfolio_id.to_string(),
                    portfolio_name: existing_pf.name.clone(),
                    portfolio_tags: existing_pf.tags.clone(),
                    units_recorded_on: if counted_as_of_date {
                        None
                    } else if used_current_fallback {
                        Some(position.updated_at.date_naive())
                    } else {
                        basis_unstated.then_some(body.as_of_date)
                    },
                    position,
                    lineage_note: None,
                })
                .collect();
            let custom_instruments = state.store.list_instruments().await.unwrap_or_default();
            let basis_str = if used_current_fallback
                && body.as_of_date < nami_core::calendar::latest_market_date()
            {
                "current_units_revalued_historically"
            } else {
                "historical_snapshot_holdings"
            };
            let opts = nami_data::valuation::MtmOptions {
                reporting_currency: effective_rep_ccy,
                as_of_date: body.as_of_date,
                scope_label: existing_pf.name.clone(),
                scope_kind: "portfolio_snapshot".to_string(),
                include_proxies: true,
                hypothetical_nav_reporting: None,
                manual_fx_usd_per_unit: std::collections::HashMap::new(),
                requested_as_of_date: Some(body.as_of_date),
                holdings_basis: Some(basis_str.to_string()),
                holdings_snapshot_id: None,
                holdings_as_of_date: Some(body.as_of_date.format("%Y-%m-%d").to_string()),
                curated_snapshot_as_of: None,
                valuation_unresolved: false,
                aggregation_conflicts: Vec::new(),
            };
            match nami_data::valuation::evaluate_positions_mtm(
                &snap_items,
                &custom_instruments,
                &[],
                state.deps.market.as_ref(),
                &opts,
            )
            .await
            {
                Ok(val) => {
                    for p in &val.positions {
                        if p.reporting_market_value.is_none()
                            || matches!(p.pricing_status, nami_core::wealth::PricingStatus::Missing)
                        {
                            missing_price_tickers.push(p.ticker.clone());
                        }
                    }
                    pricing_complete = Some(
                        missing_price_tickers.is_empty()
                            && val.coverage.missing_price_count == 0
                            && val.coverage.unknown_value_count == 0,
                    );
                    if nav.is_none() {
                        nav = Some(val.nav);
                    }
                    if gross_assets.is_none() {
                        gross_assets = Some(val.gross_assets);
                    }
                    if total_liabilities.is_none() {
                        total_liabilities = Some(val.total_liabilities);
                    }
                    if reporting_currency.is_none() {
                        reporting_currency = Some(val.reporting_currency.clone());
                    }
                    if mark_prices.is_none() {
                        let mut mp = IndexMap::new();
                        for p in &val.positions {
                            if let Some(px) = p.current_price_local {
                                // Per recorded share, so units x mark is still the value.
                                let factor = split_factor_by_ticker.get(&p.ticker).unwrap_or(&1.0);
                                mp.insert(p.ticker.clone(), px * factor);
                            }
                        }
                        if !mp.is_empty() {
                            mark_prices = Some(mp);
                        }
                    }
                    if fx_rates.is_none() && !val.fx_rates_to_reporting.is_empty() {
                        fx_rates = Some(val.fx_rates_to_reporting.clone());
                    }
                    if body.holdings.is_empty() {
                        for p in &val.positions {
                            if let Some(w) = p.weight_nav {
                                if w.is_finite() && w.abs() > 1e-9 {
                                    *holdings.entry(p.ticker.clone()).or_insert(0.0) += w;
                                }
                            }
                        }
                    }
                    if effective_pricing_date.is_none() {
                        effective_pricing_date = val
                            .run_manifest
                            .as_ref()
                            .and_then(|m| m.effective_pricing_date.clone());
                    }
                    if effective_fx_date.is_none() {
                        effective_fx_date = val
                            .run_manifest
                            .as_ref()
                            .and_then(|m| m.effective_fx_date.clone());
                    }
                    valuation_manifest = val.run_manifest.map(|mut manifest| {
                        manifest.assumptions.extend(split_notes);
                        manifest
                    });
                }
                Err(_) => {
                    pricing_complete = Some(false);
                }
            }
        } else {
            pricing_complete = Some(true);
        }
        if !body.holdings.is_empty() {
            holdings = body.holdings.clone();
        }
    } else {
        let (valid_holdings, errors) = validate_holdings(&body.holdings);
        if !errors.is_empty() {
            return Err(ApiError::bad_request_errors(errors));
        }
        holdings = valid_holdings;
        corporate_action_basis.get_or_insert_with(|| "split_adjusted_current".to_string());
    }

    let snapshot_provenance = body.snapshot_provenance.clone().or_else(|| {
        if used_current_fallback && body.as_of_date < nami_core::calendar::latest_market_date() {
            Some("backfilled_from_current".to_string())
        } else {
            Some("recorded_point_in_time".to_string())
        }
    });
    let mut snap = PortfolioSnapshotRecord {
        id: "pending".to_string(),
        portfolio_id: portfolio_id.to_string(),
        as_of_date: body.as_of_date,
        holdings,
        holdings_mode,
        position_quantities,
        positions,
        reporting_currency,
        nav,
        gross_assets,
        total_liabilities,
        mark_prices,
        fx_rates,
        cash_flows: body.cash_flows,
        corporate_action_basis,
        snapshot_provenance,
        effective_pricing_date,
        effective_fx_date,
        pricing_complete,
        missing_price_tickers,
        valuation_manifest,
        replaces_same_date: body.replaces_same_date == Some(true),
        notes: body.notes,
        created_at: Utc::now(),
        created_by: "admin".to_string(),
        owner_label: body.owner_label,
    };

    let sid = state
        .store
        .save_snapshot(portfolio_id, &snap)
        .await
        .map_err(map_store_error)?;
    state
        .audit("snapshot.create", "snapshot", Some(sid.clone()), ctx)
        .await;

    snap.id = sid;
    Ok(snap)
}

/// The cash flows of every snapshot of a date count, so a correction that repeats a deposit would
/// count it twice. Only the caller knows whether a snapshot corrects the earlier one or adds to it.
async fn check_same_date_snapshots(
    state: &AppState,
    portfolio_id: &str,
    body: &PortfolioSnapshotRequest,
) -> Result<(), ApiError> {
    if body.replaces_same_date == Some(false) {
        return Ok(());
    }
    let mut same_date = state
        .store
        .list_snapshots(portfolio_id)
        .await
        .map_err(map_store_error)?;
    same_date.retain(|snapshot| snapshot.as_of_date == body.as_of_date);
    if body.replaces_same_date == Some(true) {
        if !same_date.is_empty() {
            return Ok(());
        }
        return Err(ApiError::conflict(format!(
            "There is no snapshot of {} to replace, so nothing was saved. Check the date, or save \
             this as a new snapshot (without replaces_same_date).",
            body.as_of_date
        )));
    }
    let repeated_by_key = |flow: &SnapshotCashFlow| {
        flow.idempotency_key.is_some()
            && body
                .cash_flows
                .iter()
                .any(|sent| sent.idempotency_key == flow.idempotency_key)
    };
    let recorded: Vec<String> = PortfolioSnapshotRecord::in_effect(same_date)
        .iter()
        .flat_map(|snapshot| &snapshot.cash_flows)
        .filter(|flow| !repeated_by_key(flow))
        .map(|flow| format!("{} {} {}", flow.kind, flow.amount, flow.currency))
        .collect();
    if recorded.is_empty() {
        return Ok(());
    }
    Err(ApiError::conflict(format!(
        "A snapshot of {} already has cash flows: {}. Set replaces_same_date to true if this \
         snapshot corrects it, so that only this one counts, or to false to count those cash \
         flows as well.",
        body.as_of_date,
        recorded.join(", ")
    )))
}

fn same_quantities(a: &IndexMap<String, f64>, b: &IndexMap<String, f64>) -> bool {
    let normalized = |m: &IndexMap<String, f64>| -> std::collections::BTreeMap<String, f64> {
        m.iter()
            .map(|(k, v)| (k.trim().to_ascii_uppercase(), *v))
            .collect()
    };
    let (a, b) = (normalized(a), normalized(b));
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|((ka, va), (kb, vb))| ka == kb && (va - vb).abs() <= 1e-9 * vb.abs().max(1.0))
}

/// `POST /api/portfolios/{portfolio_id}/snapshots` — admin-only dated holdings snapshot
/// with future-date look-ahead guard and `validate_holdings`.
pub async fn create_portfolio_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
    AppJson(body): AppJson<PortfolioSnapshotRequest>,
) -> Result<Json<PortfolioSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Creating portfolio snapshots")?;
    let snap = create_validated_snapshot(&state, &portfolio_id, body, Some(&ctx)).await?;
    Ok(Json(snap))
}

/// `GET /api/portfolios/{portfolio_id}/snapshots` — admin-only list of snapshots for a portfolio.
pub async fn list_portfolio_snapshots(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path(portfolio_id): Path<String>,
) -> Result<Json<Vec<PortfolioSnapshotRecord>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Listing portfolio snapshots")?;

    if state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(map_store_error)?
        .is_none()
    {
        return Err(ApiError::not_found(format!(
            "Portfolio {portfolio_id} not found."
        )));
    }

    let snapshots = state
        .store
        .list_snapshots(&portfolio_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(snapshots))
}

/// `GET /api/portfolios/{portfolio_id}/snapshots/{snapshot_id}` — admin-only single snapshot read.
pub async fn get_portfolio_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path((portfolio_id, snapshot_id)): Path<(String, String)>,
) -> Result<Json<PortfolioSnapshotRecord>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading portfolio snapshots")?;

    let snap = state
        .store
        .get_snapshot(&portfolio_id, &snapshot_id)
        .await
        .map_err(map_store_error)?;
    let Some(record) = snap else {
        return Err(ApiError::not_found(format!(
            "Snapshot {snapshot_id} not found under portfolio {portfolio_id}."
        )));
    };
    Ok(Json(record))
}

/// `DELETE /api/portfolios/{portfolio_id}/snapshots/{snapshot_id}` — admin-only snapshot delete.
pub async fn delete_portfolio_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    Path((portfolio_id, snapshot_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Deleting portfolio snapshots")?;

    if state
        .store
        .get_snapshot(&portfolio_id, &snapshot_id)
        .await
        .map_err(map_store_error)?
        .is_none()
    {
        return Err(ApiError::not_found(format!(
            "Snapshot {snapshot_id} not found under portfolio {portfolio_id}."
        )));
    }

    state
        .store
        .delete_snapshot(&portfolio_id, &snapshot_id)
        .await
        .map_err(map_store_error)?;
    state
        .audit("snapshot.delete", "snapshot", Some(snapshot_id), Some(&ctx))
        .await;
    Ok(StatusCode::NO_CONTENT)
}

fn default_audit_limit() -> i64 {
    100
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default = "default_audit_limit")]
    pub limit: i64,
}

/// `GET /api/audit` — admin-only audit log (limit in `[1, 500]`).
pub async fn audit_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppQuery(query): AppQuery<AuditQuery>,
) -> Result<Json<Vec<AuditEntry>>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Reading the audit log")?;
    if !(1..=500).contains(&query.limit) {
        return Err(ApiError::bad_request("limit must be in [1, 500]."));
    }

    let entries = state
        .store
        .list_audit(query.limit as usize)
        .await
        .map_err(map_store_error)?;
    Ok(Json(entries))
}

/// `GET /api/export` — admin-only full saved-analytics JSON export attachment.
pub async fn export_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Exporting data")?;

    let payload = state.store.export_all().await.map_err(map_store_error)?;
    let body = serde_json::to_string_pretty(&payload)
        .map_err(|e| ApiError::internal(format!("Failed to serialize export JSON: {e}")))?;

    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response.headers_mut().insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"nami-export.json\""),
    );
    Ok(response)
}

/// `POST /api/admin/purge` — admin-only destructive purge requiring `{"confirm":"DELETE"}`.
/// Preserves the audit trail and records a trailing `admin.purge` entry.
pub async fn purge_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<PurgeRequest>,
) -> Result<Json<PurgeResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Purging data")?;
    if body.confirm != "DELETE" {
        return Err(ApiError::bad_request(
            "Confirmation required: send {\"confirm\":\"DELETE\"}.",
        ));
    }

    let counts = state.store.purge_all().await.map_err(map_store_error)?;
    state.audit("admin.purge", "all", None, Some(&ctx)).await;
    Ok(Json(counts))
}
