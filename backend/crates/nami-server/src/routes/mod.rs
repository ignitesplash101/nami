pub mod auth;
pub mod health;
pub mod portfolios;
pub mod saved;
pub mod scenarios;

use std::sync::OnceLock;

use axum::extract::Extension;
use axum::Router;
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::errors::Result;
use nami_core::events::load_events;
use nami_core::portfolio::{sample_as_of, sample_portfolios, validate_holdings, Portfolio};
use nami_core::schemas::{AccessPermissions, AccessResponse, AnalogEventResponse};

use crate::context::RequestContext;
use crate::errors::ApiError;
use crate::security;
use crate::state::AppState;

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
    AccessResponse {
        access_mode: mode.to_string(),
        admin_available,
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

/// Bridge helper for upstream `nami-data`/`nami-llm` futures whose internal
/// `stream::iter(...).buffer_unordered(...)` closures trigger rustc's higher-ranked
/// lifetime `Send` limitation (rust-lang/rust#100013) under `axum` handlers and
/// `tokio::spawn`. Executes the future on the current Tokio runtime handle from a
/// blocking pool worker so callers stay `Send + 'static` without modifying sibling crates.
pub(crate) async fn run_non_send_bridge<F, Fut, T>(make_fut: F) -> T
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T>,
    T: Send + 'static,
{
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(make_fut()))
        .await
        .expect("async bridge worker panicked")
}

/// Detached variant of [`run_non_send_bridge`] for SSE stream workers that must
/// continue warming caches / single-flight even if the HTTP client disconnects.
pub(crate) fn spawn_non_send_bridge<F, Fut>(make_fut: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        handle.block_on(make_fut());
    });
}

/// Mount all 44 `/api/*` endpoints onto a single stateful router.
pub fn api_router() -> Router<AppState> {
    Router::new()
        .merge(health::router())
        .merge(auth::router())
        .merge(portfolios::router())
        .merge(scenarios::router())
        .merge(saved::router())
}
