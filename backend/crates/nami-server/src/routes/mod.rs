pub mod analysis;
pub mod auth;
pub mod health;
pub mod personal_wealth;
pub mod portfolios;
pub mod predictive_stress;
pub mod saved;
pub mod scenarios;
pub mod wealth;

use std::sync::OnceLock;

use axum::extract::Extension;
use axum::Router;
use chrono::NaiveDate;
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::errors::Result;
use nami_core::events::load_events;
use nami_core::portfolio::{
    sample_as_of, sample_portfolios, validate_holdings, validate_quantities, Portfolio,
};
use nami_core::schemas::{
    AccessPermissions, AccessResponse, AnalogEventResponse, PortfolioHoldingsMode,
    SavedPortfolioRecord,
};
use nami_data::mark_book;

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, map_store_error, ApiError};
use crate::security;
use crate::state::AppState;

pub const SAVED_PORTFOLIO_KEY_PREFIX: &str = "saved:";

/// Resolved admin-saved portfolio loaded from persistence.
pub struct ResolvedSavedPortfolio {
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub position_quantities: Option<IndexMap<String, f64>>,
    pub default_nav: Option<f64>,
    pub reporting_currency: Option<String>,
    pub record: SavedPortfolioRecord,
}

/// Extract a saved portfolio ID from either `saved_portfolio_id` or a `"saved:<id>"` `portfolio_key`
/// (case-insensitive on the `"saved:"` prefix so visitors cannot bypass checks with casing tricks).
pub fn extract_saved_portfolio_id<'a>(
    saved_portfolio_id: Option<&'a str>,
    portfolio_key: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(id) = saved_portfolio_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(strip_saved_prefix(id).unwrap_or(id));
    }
    strip_saved_prefix(portfolio_key?.trim())
}

/// The ID in `"saved:<id>"`, if there is one. `get` keeps a key whose sixth byte falls
/// inside a multi-byte character from panicking.
fn strip_saved_prefix(key: &str) -> Option<&str> {
    let at = SAVED_PORTFOLIO_KEY_PREFIX.len();
    key.get(..at)
        .filter(|head| head.eq_ignore_ascii_case(SAVED_PORTFOLIO_KEY_PREFIX))?;
    Some(key[at..].trim()).filter(|id| !id.is_empty())
}

/// Load and validate a saved admin portfolio by ID (falls back to latest dated snapshot if
/// a legacy weight portfolio has no inline holdings yet).
pub async fn resolve_saved_portfolio(
    state: &AppState,
    saved_portfolio_id: &str,
) -> std::result::Result<ResolvedSavedPortfolio, ApiError> {
    let record = state
        .store
        .get_portfolio(saved_portfolio_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Saved portfolio '{saved_portfolio_id}' not found."))
        })?;

    let portfolio_key = format!("{SAVED_PORTFOLIO_KEY_PREFIX}{}", record.id);

    if record.holdings_mode == PortfolioHoldingsMode::Shares {
        let Some(ref raw_qtys) = record.position_quantities else {
            return Err(ApiError::bad_request(format!(
                "Saved shares portfolio '{}' has no position quantities.",
                record.name
            )));
        };
        let (quantities, errors) = validate_quantities(raw_qtys);
        if !errors.is_empty() {
            return Err(ApiError::bad_request_errors(errors));
        }
        let total: f64 = quantities.values().sum();
        let provisional: IndexMap<String, f64> = quantities
            .iter()
            .map(|(t, &q)| (t.clone(), q / total))
            .collect();
        let portfolio = Portfolio::new(
            record.name.clone(),
            record.description.clone(),
            provisional,
            record.benchmark.clone(),
        )
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let reporting_currency = record
            .reporting_currency
            .clone()
            .or_else(|| Some("USD".to_string()));
        return Ok(ResolvedSavedPortfolio {
            portfolio,
            portfolio_key,
            position_quantities: Some(quantities),
            default_nav: None,
            reporting_currency,
            record,
        });
    }

    let raw_holdings = if !record.holdings.is_empty() {
        record.holdings.clone()
    } else {
        let snapshots = state
            .store
            .list_snapshots(&record.id)
            .await
            .map_err(map_store_error)?;
        match snapshots.into_iter().next() {
            Some(latest) => latest.holdings,
            None => {
                return Err(ApiError::bad_request(format!(
                    "Saved portfolio '{}' has no holdings or snapshots yet.",
                    record.name
                )));
            }
        }
    };

    let (holdings, errors) = validate_holdings(&raw_holdings);
    if !errors.is_empty() {
        return Err(ApiError::bad_request_errors(errors));
    }
    let portfolio = Portfolio::new(
        record.name.clone(),
        record.description.clone(),
        holdings,
        record.benchmark.clone(),
    )
    .map_err(|e| ApiError::bad_request(e.to_string()))?;

    Ok(ResolvedSavedPortfolio {
        portfolio,
        portfolio_key,
        position_quantities: None,
        default_nav: record.default_nav,
        reporting_currency: record.reporting_currency.clone(),
        record,
    })
}

/// Resolve a saved admin portfolio into a weight-space [`Portfolio`], automatically marking
/// `Shares` (MTM) books to market at `as_of` (or latest NYSE close) so free-engine and
/// multi-horizon endpoints work seamlessly on MTM books too.
pub async fn resolve_saved_portfolio_as_weights(
    state: &AppState,
    saved_portfolio_id: &str,
    as_of: Option<NaiveDate>,
) -> std::result::Result<(Portfolio, String), ApiError> {
    let book = resolve_saved_book_marked(state, saved_portfolio_id, as_of, None).await?;
    Ok((book.portfolio, book.portfolio_key))
}

/// A saved book in weight space plus the money those weights are a share of.
pub struct MarkedSavedBook {
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    /// `None` only for a weights book saved without a notional.
    pub nav: Option<f64>,
    pub currency: String,
}

pub async fn resolve_saved_book_marked(
    state: &AppState,
    saved_portfolio_id: &str,
    as_of: Option<NaiveDate>,
    reporting_currency: Option<&str>,
) -> std::result::Result<MarkedSavedBook, ApiError> {
    let clean_id = saved_portfolio_id.trim();
    if let Some(rec) = state
        .store
        .get_portfolio(clean_id)
        .await
        .map_err(map_store_error)?
    {
        if !rec.positions.is_empty() {
            let portfolio_key = format!("{SAVED_PORTFOLIO_KEY_PREFIX}{}", rec.id);
            let sel = nami_core::wealth::UnifiedPortfolioSelector {
                portfolio_id: Some(rec.id.clone()),
                reporting_currency: reporting_currency
                    .map(str::to_string)
                    .or_else(|| rec.reporting_currency.clone()),
                as_of_date: as_of,
                include_proxies: true,
                ..Default::default()
            };
            let (sel_meta, val) = crate::wealth_service::evaluate_selector_mtm(
                state,
                &sel,
                std::collections::HashMap::new(),
            )
            .await?;
            let portfolio =
                crate::wealth_service::risk_portfolio_from_valuation(&val, sel_meta.benchmark)?;
            return Ok(MarkedSavedBook {
                portfolio,
                portfolio_key,
                nav: Some(val.modeled_capital()),
                currency: val.reporting_currency,
            });
        }
    }
    let resolved = resolve_saved_portfolio(state, saved_portfolio_id).await?;
    if let Some(ref qtys) = resolved.position_quantities {
        let mark_date = as_of.unwrap_or_else(latest_market_date);
        let ccy = reporting_currency
            .or(resolved.reporting_currency.as_deref())
            .unwrap_or("USD");
        let marked = mark_book(qtys, mark_date, ccy, state.deps.market.as_ref())
            .await
            .map_err(map_free_engine_error)?;
        let portfolio = Portfolio::new(
            resolved.record.name,
            resolved.record.description,
            marked.weights,
            resolved.record.benchmark,
        )
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
        Ok(MarkedSavedBook {
            portfolio,
            portfolio_key: resolved.portfolio_key,
            nav: Some(marked.nav),
            currency: marked.reporting_currency,
        })
    } else {
        Ok(MarkedSavedBook {
            portfolio: resolved.portfolio,
            portfolio_key: resolved.portfolio_key,
            nav: resolved.default_nav,
            currency: reporting_currency
                .map(str::to_string)
                .or(resolved.reporting_currency)
                .unwrap_or_else(|| "USD".to_string()),
        })
    }
}

/// Extract the middleware-installed [`RequestContext`], falling back cleanly if
/// a route is invoked directly without the middleware layer in unit tests.
pub fn extract_context(ext: Option<Extension<RequestContext>>) -> RequestContext {
    ext.map(|Extension(ctx)| ctx)
        .unwrap_or_else(|| RequestContext::new(String::new(), "unknown".to_string()))
}

/// Process-cached map of all historical analog events for API responses.
pub fn cached_analog_events() -> Result<&'static IndexMap<String, AnalogEventResponse>> {
    static ANALOGS: OnceLock<IndexMap<String, AnalogEventResponse>> = OnceLock::new();
    if let Some(cached) = ANALOGS.get() {
        return Ok(cached);
    }
    let events = load_events()?;
    let mut map = IndexMap::with_capacity(events.len());
    for (event_id, ev) in events {
        map.insert(
            event_id.clone(),
            AnalogEventResponse {
                event_id: ev.id.clone(),
                name: ev.name.clone(),
                start_date: ev.start_date.format("%Y-%m-%d").to_string(),
                end_date: ev.end_date.format("%Y-%m-%d").to_string(),
                tags: ev.tags.clone(),
                description: ev.description.clone(),
            },
        );
    }
    let _ = ANALOGS.set(map);
    Ok(ANALOGS.get().expect("analog events initialized"))
}

pub fn build_permissions(mode: &str) -> AccessPermissions {
    AccessPermissions {
        custom_portfolio: security::can_use_custom_portfolio(mode),
        free_text_scenario: security::can_use_free_text_scenario(mode),
        narrative_decomposition: security::can_use_narrative_decomposition(mode),
    }
}

pub fn build_access_response(mode: &str, admin_available: bool) -> AccessResponse {
    build_access_response_full(mode, admin_available, false, false)
}

pub fn build_access_response_with_mfa(
    mode: &str,
    admin_available: bool,
    mfa_required: bool,
) -> AccessResponse {
    build_access_response_full(mode, admin_available, mfa_required, false)
}

pub fn build_access_response_full(
    mode: &str,
    admin_available: bool,
    mfa_required: bool,
    predictive_stress_enabled: bool,
) -> AccessResponse {
    build_access_response_with_flags(
        mode,
        admin_available,
        mfa_required,
        predictive_stress_enabled,
        false,
    )
}

pub fn build_access_response_with_flags(
    mode: &str,
    admin_available: bool,
    mfa_required: bool,
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
) -> AccessResponse {
    build_access_response_all_flags(
        mode,
        admin_available,
        mfa_required,
        predictive_stress_enabled,
        personal_wealth_enabled,
        false,
    )
}

pub fn build_access_response_all_flags(
    mode: &str,
    admin_available: bool,
    mfa_required: bool,
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
    interactive_analysis_enabled: bool,
) -> AccessResponse {
    AccessResponse {
        access_mode: mode.to_string(),
        admin_available,
        mfa_required,
        predictive_stress_enabled: mode == "admin" && predictive_stress_enabled,
        personal_wealth_enabled: mode == "admin" && personal_wealth_enabled,
        interactive_analysis_enabled: mode == "admin" && interactive_analysis_enabled,
        permissions: build_permissions(mode),
        latest_market_date: latest_market_date().format("%Y-%m-%d").to_string(),
        sample_weights_as_of: sample_as_of().unwrap_or("unknown").to_string(),
    }
}

/// Resolve a sample or custom weight portfolio enforcing visitor/admin rules.
/// Returns `(Portfolio, portfolio_key)` where `portfolio_key` is either the sample
/// key or `"custom"`.
pub fn resolve_portfolio(
    portfolio_key: Option<&str>,
    portfolio_name: Option<&str>,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
    mode: &str,
) -> std::result::Result<(Portfolio, String), ApiError> {
    let samples = sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;

    if mode == "visitor" {
        let Some(key) = portfolio_key else {
            return Err(ApiError::forbidden(
                "Visitor mode requires a sample portfolio.",
            ));
        };
        let Some(sample) = samples.get(key) else {
            return Err(ApiError::forbidden(
                "Visitor mode requires a sample portfolio.",
            ));
        };
        return Ok((sample.clone(), key.to_string()));
    }

    if let Some(raw_holdings) = portfolio_holdings {
        let (holdings, errors) = validate_holdings(raw_holdings);
        if !errors.is_empty() {
            return Err(ApiError::bad_request_errors(errors));
        }
        let name = portfolio_name
            .filter(|s| !s.is_empty())
            .unwrap_or("Custom")
            .to_string();
        let book = Portfolio::new(name, "User-edited portfolio", holdings, None)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        return Ok((book, "custom".to_string()));
    }

    if let Some(key) = portfolio_key {
        if let Some(sample) = samples.get(key) {
            return Ok((sample.clone(), key.to_string()));
        }
    }

    Err(ApiError::bad_request(
        "Portfolio key or custom holdings are required.",
    ))
}

/// Mount all `/api/*` endpoints onto a single stateful router.
pub fn api_router(state: AppState) -> Router<AppState> {
    Router::new()
        .merge(health::router())
        .merge(auth::router())
        .merge(portfolios::router())
        .merge(scenarios::router())
        .merge(saved::router())
        .merge(wealth::router(state.clone()))
        .merge(predictive_stress::router(state.clone()))
        .merge(personal_wealth::router(state))
        .merge(analysis::router())
}
