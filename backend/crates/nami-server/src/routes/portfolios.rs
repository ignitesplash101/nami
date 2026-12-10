use std::collections::HashMap;
use std::sync::OnceLock;

use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::header::CACHE_CONTROL;
use http::{HeaderMap, HeaderValue};
use indexmap::IndexMap;
use nami_core::portfolio::{
    sample_portfolios as load_sample_portfolios, ticker_metadata as load_ticker_metadata,
    validate_holdings, Portfolio, TickerMetaEntry,
};
use nami_core::schemas::{
    BookProfileRequest, BookProfileResponse, EventsReplayRequest, EventsReplayResponse,
    PortfolioValidationRequest, PortfolioValidationResponse, SamplePortfolioResponse,
    ShockCompletionRequest, ShockCompletionResponse, StressPackRequest, StressPackResponse,
    TickerMetadataResponse,
};
use nami_core::universe::{factor_metadata, FactorMetadata};
use nami_llm::{
    compute_book_profile, compute_events_replay, compute_shock_completion, compute_stress_pack,
};
use serde::Deserialize;

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, ApiError, AppJson, AppQuery};
use crate::routes::{
    extract_context, resolve_portfolio, run_non_send_bridge, spawn_non_send_bridge,
};
use crate::sse::{sse_channel, sse_response_from_rx, SseEvent};
use crate::state::AppState;

const PUBLIC_CACHE_300: &str = "public, max-age=300";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/portfolios/samples", get(sample_portfolios))
        .route("/api/portfolios/ticker-metadata", get(ticker_metadata))
        .route("/api/factors", get(factors))
        .route("/api/portfolio/validate", post(validate_portfolio))
        .route("/api/portfolios/profile", post(book_profile))
        .route("/api/portfolios/profile-stream", post(book_profile_stream))
        .route("/api/portfolios/events-replay", post(events_replay))
        .route(
            "/api/portfolios/events-replay-stream",
            post(events_replay_stream),
        )
        .route("/api/portfolios/stress-pack", post(stress_pack))
        .route(
            "/api/portfolios/stress-pack-stream",
            post(stress_pack_stream),
        )
        .route("/api/factors/complete-shocks", post(complete_shocks))
}

fn cached_sample_portfolios() -> Result<&'static Vec<SamplePortfolioResponse>, ApiError> {
    static SAMPLES: OnceLock<Vec<SamplePortfolioResponse>> = OnceLock::new();
    if let Some(cached) = SAMPLES.get() {
        return Ok(cached);
    }
    let samples = load_sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
    let payload: Vec<SamplePortfolioResponse> = samples
        .iter()
        .map(|(key, p)| SamplePortfolioResponse {
            key: key.clone(),
            name: p.name.clone(),
            description: p.description.clone(),
            holdings: p.holdings.clone(),
            benchmark: p.benchmark.clone(),
        })
        .collect();
    let _ = SAMPLES.set(payload);
    Ok(SAMPLES.get().expect("sample portfolios initialized"))
}

fn cached_factors() -> &'static Vec<FactorMetadata> {
    static FACTORS_CACHE: OnceLock<Vec<FactorMetadata>> = OnceLock::new();
    FACTORS_CACHE.get_or_init(factor_metadata)
}

/// `GET /api/portfolios/samples` — curated sample equity books.
pub async fn sample_portfolios() -> Result<Response, ApiError> {
    let payload = cached_sample_portfolios()?;
    let mut response = Json(payload).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct TickerMetadataQuery {
    pub tickers: Option<String>,
}

/// `GET /api/portfolios/ticker-metadata?tickers=...` — sector/country tags with
/// `{"sector": "Unknown", "country": "Unknown"}` fallback for unknown tickers.
pub async fn ticker_metadata(
    AppQuery(query): AppQuery<TickerMetadataQuery>,
) -> Result<Response, ApiError> {
    let baked = load_ticker_metadata().map_err(|e| ApiError::internal(e.to_string()))?;
    let meta: HashMap<String, TickerMetaEntry> = match query.tickers.as_deref() {
        None | Some("") => baked.clone(),
        Some(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|t| {
                let upper = t.to_ascii_uppercase();
                let entry = baked
                    .get(&upper)
                    .cloned()
                    .unwrap_or_else(|| TickerMetaEntry {
                        sector: "Unknown".to_string(),
                        country: "Unknown".to_string(),
                    });
                (upper, entry)
            })
            .collect(),
    };

    let mut response = Json(TickerMetadataResponse { ticker_meta: meta }).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    Ok(response)
}

/// `GET /api/factors` — 26-factor universe metadata.
pub async fn factors() -> Response {
    let mut response = Json(cached_factors()).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    response
}

/// `POST /api/portfolio/validate` — validate & normalize raw portfolio weight rows.
pub async fn validate_portfolio(
    AppJson(body): AppJson<PortfolioValidationRequest>,
) -> Json<PortfolioValidationResponse> {
    let (holdings, errors) = validate_holdings(&body.holdings);
    let total_weight: f64 = holdings.values().sum();
    Json(PortfolioValidationResponse {
        ok: errors.is_empty(),
        errors,
        normalized_holdings: holdings,
        total_weight,
    })
}

fn resolve_free_engine_portfolio(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    portfolio_key: Option<&str>,
    portfolio_name: Option<&str>,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
) -> Result<Portfolio, ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    if mode == "visitor" && (portfolio_holdings.is_some() || portfolio_name.is_some()) {
        return Err(ApiError::forbidden(
            "Visitor mode does not support: portfolio_holdings, portfolio_name.",
        ));
    }
    let (portfolio, _key) =
        resolve_portfolio(portfolio_key, portfolio_name, portfolio_holdings, mode)?;
    Ok(portfolio)
}

/// `POST /api/portfolios/profile` — LLM-free book factor exposures & regression fit quality.
pub async fn book_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<BookProfileRequest>,
) -> Result<Json<BookProfileResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_free_engine_portfolio(
        &state,
        &headers,
        &ctx,
        body.portfolio_key.as_deref(),
        body.portfolio_name.as_deref(),
        body.portfolio_holdings.as_ref(),
    )?;
    let profile = compute_book_profile(&state.deps, &portfolio)
        .await
        .map_err(map_free_engine_error)?;
    Ok(Json(profile))
}

/// `POST /api/portfolios/profile-stream` — SSE streaming variant of `/api/portfolios/profile`.
pub async fn book_profile_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<BookProfileRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_free_engine_portfolio(
        &state,
        &headers,
        &ctx,
        body.portfolio_key.as_deref(),
        body.portfolio_name.as_deref(),
        body.portfolio_holdings.as_ref(),
    )?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    tokio::spawn(async move {
        let _ = tx
            .send(SseEvent::Stage {
                stage: "market".to_string(),
                status: "start".to_string(),
            })
            .await;
        match compute_book_profile(&deps, &portfolio).await {
            Ok(profile) => match serde_json::to_value(profile) {
                Ok(result) => {
                    let _ = tx.send(SseEvent::Done { result }).await;
                }
                Err(err) => {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: format!("Failed to serialize book profile: {err}"),
                            code: None,
                        })
                        .await;
                }
            },
            Err(err) => {
                let _ = tx
                    .send(SseEvent::Error {
                        message: err.to_string(),
                        code: err.sse_error_code(),
                    })
                    .await;
            }
        }
    });

    Ok(sse_response_from_rx(rx))
}

/// `POST /api/portfolios/events-replay` — LLM-free replay across all 31 historical events.
pub async fn events_replay(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<EventsReplayRequest>,
) -> Result<Json<EventsReplayResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_free_engine_portfolio(
        &state,
        &headers,
        &ctx,
        body.portfolio_key.as_deref(),
        body.portfolio_name.as_deref(),
        body.portfolio_holdings.as_ref(),
    )?;
    let deps = state.deps.clone();
    let replay =
        run_non_send_bridge(move || async move { compute_events_replay(&deps, &portfolio).await })
            .await
            .map_err(map_free_engine_error)?;
    Ok(Json(replay))
}

async fn events_replay_worker(
    deps: std::sync::Arc<nami_llm::ScenarioEngineDeps>,
    portfolio: Portfolio,
    tx: tokio::sync::mpsc::Sender<SseEvent>,
) {
    let _ = tx
        .send(SseEvent::Stage {
            stage: "market".to_string(),
            status: "start".to_string(),
        })
        .await;
    match compute_events_replay(&deps, &portfolio).await {
        Ok(replay) => match serde_json::to_value(replay) {
            Ok(result) => {
                let _ = tx.send(SseEvent::Done { result }).await;
            }
            Err(err) => {
                let _ = tx
                    .send(SseEvent::Error {
                        message: format!("Failed to serialize events replay: {err}"),
                        code: None,
                    })
                    .await;
            }
        },
        Err(err) => {
            let _ = tx
                .send(SseEvent::Error {
                    message: err.to_string(),
                    code: err.sse_error_code(),
                })
                .await;
        }
    }
}

/// `POST /api/portfolios/events-replay-stream` — SSE streaming variant of `/api/portfolios/events-replay`.
pub async fn events_replay_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<EventsReplayRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_free_engine_portfolio(
        &state,
        &headers,
        &ctx,
        body.portfolio_key.as_deref(),
        body.portfolio_name.as_deref(),
        body.portfolio_holdings.as_ref(),
    )?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    spawn_non_send_bridge(move || events_replay_worker(deps, portfolio, tx));

    Ok(sse_response_from_rx(rx))
}

fn resolve_stress_pack_portfolio(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &StressPackRequest,
) -> Result<Portfolio, ApiError> {
    // Tag access_mode for observability; stress pack is zero-LLM and open to visitors
    // on both sample books and custom weight holdings.
    let _ = state.access_mode(headers, Some(ctx));

    if let Some(ref raw_holdings) = body.portfolio_holdings {
        let (holdings, errors) = validate_holdings(raw_holdings);
        if !errors.is_empty() {
            return Err(ApiError::bad_request_errors(errors));
        }
        let name = body
            .portfolio_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Custom portfolio")
            .to_string();
        let benchmark = body
            .benchmark
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        return Portfolio::new(name, "User-supplied portfolio", holdings, benchmark)
            .map_err(|e| ApiError::bad_request(e.to_string()));
    }

    let samples = load_sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
    if let Some(ref key) = body.portfolio_key {
        if !key.is_empty() {
            let Some(sample) = samples.get(key) else {
                return Err(ApiError::bad_request(format!(
                    "Unknown sample portfolio: {key}"
                )));
            };
            return Ok(sample.clone());
        }
    }

    samples
        .get("msci_world")
        .cloned()
        .ok_or_else(|| ApiError::internal("Default sample portfolio 'msci_world' missing."))
}

/// `POST /api/portfolios/stress-pack` — zero-LLM 9-scenario stress pack (open to visitors
/// on both sample and custom books; defaults to `msci_world`).
pub async fn stress_pack(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<StressPackRequest>,
) -> Result<Json<StressPackResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_stress_pack_portfolio(&state, &headers, &ctx, &body)?;
    let deps = state.deps.clone();
    let benchmark = body.benchmark;
    let response = run_non_send_bridge(move || async move {
        compute_stress_pack(&deps, &portfolio, benchmark.as_deref()).await
    })
    .await
    .map_err(map_free_engine_error)?;
    Ok(Json(response))
}

async fn stress_pack_worker(
    deps: std::sync::Arc<nami_llm::ScenarioEngineDeps>,
    portfolio: Portfolio,
    benchmark: Option<String>,
    tx: tokio::sync::mpsc::Sender<SseEvent>,
) {
    let _ = tx
        .send(SseEvent::Stage {
            stage: "market".to_string(),
            status: "start".to_string(),
        })
        .await;
    match compute_stress_pack(&deps, &portfolio, benchmark.as_deref()).await {
        Ok(pack) => match serde_json::to_value(pack) {
            Ok(result) => {
                let _ = tx.send(SseEvent::Done { result }).await;
            }
            Err(err) => {
                let _ = tx
                    .send(SseEvent::Error {
                        message: format!("Failed to serialize stress pack: {err}"),
                        code: None,
                    })
                    .await;
            }
        },
        Err(err) => {
            let _ = tx
                .send(SseEvent::Error {
                    message: err.to_string(),
                    code: err.sse_error_code(),
                })
                .await;
        }
    }
}

/// `POST /api/portfolios/stress-pack-stream` — SSE streaming variant of `/api/portfolios/stress-pack`.
pub async fn stress_pack_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<StressPackRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let portfolio = resolve_stress_pack_portfolio(&state, &headers, &ctx, &body)?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let benchmark = body.benchmark;
    spawn_non_send_bridge(move || stress_pack_worker(deps, portfolio, benchmark, tx));

    Ok(sse_response_from_rx(rx))
}

/// `POST /api/factors/complete-shocks` — zero-LLM Ledoit-Wolf Gaussian shock completion,
/// Mahalanobis plausibility, and leave-one-out `tensioned_shocks`.
pub async fn complete_shocks(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ShockCompletionRequest>,
) -> Result<Json<ShockCompletionResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let _ = state.access_mode(&headers, Some(&ctx));

    let portfolio_ref: Option<Portfolio> = if body.exposures.is_none() {
        if let Some(ref raw_holdings) = body.portfolio_holdings {
            let (holdings, errors) = validate_holdings(raw_holdings);
            if !errors.is_empty() {
                return Err(ApiError::bad_request_errors(errors));
            }
            let name = body
                .portfolio_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Custom portfolio")
                .to_string();
            Some(
                Portfolio::new(name, "User-supplied portfolio", holdings, None)
                    .map_err(|e| ApiError::bad_request(e.to_string()))?,
            )
        } else if let Some(ref key) = body.portfolio_key {
            if !key.is_empty() {
                let samples =
                    load_sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
                let Some(sample) = samples.get(key) else {
                    return Err(ApiError::bad_request(format!(
                        "Unknown sample portfolio: {key}"
                    )));
                };
                Some(sample.clone())
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let result = compute_shock_completion(
        &state.deps,
        &body.anchors,
        body.horizon_weeks,
        body.exposures.as_ref(),
        portfolio_ref.as_ref(),
    )
    .await
    .map_err(map_free_engine_error)?;

    Ok(Json(result))
}
