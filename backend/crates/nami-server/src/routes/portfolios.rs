use std::collections::HashMap;
use std::sync::OnceLock;

use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use http::header::CACHE_CONTROL;
use http::{HeaderMap, HeaderValue};
use indexmap::IndexMap;
use nami_core::calendar::{latest_market_date, validate_market_date};
use nami_core::portfolio::{
    sample_portfolios as load_sample_portfolios, ticker_metadata as load_ticker_metadata,
    validate_holdings, validate_nav, Portfolio, TickerMetaEntry,
};
use nami_core::schemas::{
    BookProfileRequest, BookProfileResponse, EventsReplayRequest, EventsReplayResponse,
    HorizonPathRequest, HorizonPathResponse, PortfolioOptimizeRequest, PortfolioOptimizeResponse,
    PortfolioValidationRequest, PortfolioValidationResponse, SamplePortfolioResponse,
    ShockCompletionRequest, ShockCompletionResponse, StressPackRequest, StressPackResponse,
    TickerMetadataResponse,
};
use nami_core::traits::NoopProgress;
use nami_core::universe::{factor_metadata, FactorMetadata};
use nami_data::mark_book;
use nami_llm::{
    compute_book_profile, compute_events_replay, compute_horizon_path_free,
    compute_shock_completion, compute_stress_pack, optimize_portfolio,
    OptimizePortfolioEngineRequest,
};
use serde::Deserialize;

use crate::context::RequestContext;
use crate::errors::{map_free_engine_error, ApiError, AppJson, AppQuery};
use crate::routes::{
    extract_context, extract_saved_portfolio_id, resolve_portfolio, resolve_saved_portfolio,
    resolve_saved_portfolio_as_weights,
};
use crate::sse::{sse_channel, sse_response_from_rx_abort_on_drop, ChannelProgressSink, SseEvent};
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
        .route("/api/portfolios/optimize", post(optimize_portfolio_route))
        .route(
            "/api/portfolios/optimize-stream",
            post(optimize_portfolio_stream),
        )
        .route("/api/portfolios/monte-carlo", post(monte_carlo_route))
        .route("/api/factors/complete-shocks", post(complete_shocks))
        .route(
            "/api/factors/complete-horizon-path",
            post(complete_horizon_path),
        )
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

/// `GET /api/factors` — 28-factor universe metadata.
pub async fn factors() -> Response {
    let mut response = Json(cached_factors()).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    response
}

/// `POST /api/portfolio/validate` — admin-only validation & normalization of raw portfolio weight rows.
pub async fn validate_portfolio(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<PortfolioValidationRequest>,
) -> Result<Json<PortfolioValidationResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Validating custom portfolios")?;
    let (holdings, errors) = validate_holdings(&body.holdings);
    let net_exposure: f64 = holdings.values().sum();
    let gross_exposure: f64 = holdings.values().map(|w| w.abs()).sum();
    Ok(Json(PortfolioValidationResponse {
        ok: errors.is_empty(),
        errors,
        normalized_holdings: holdings,
        total_weight: net_exposure,
        gross_exposure: Some(gross_exposure),
        net_exposure: Some(net_exposure),
    }))
}

struct FreeEngineSelector<'a> {
    portfolio_key: Option<&'a str>,
    saved_portfolio_id: Option<&'a str>,
    group_id: Option<&'a str>,
    portfolio_name: Option<&'a str>,
    portfolio_holdings: Option<&'a IndexMap<String, f64>>,
}

async fn resolve_free_engine_portfolio(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    sel_in: FreeEngineSelector<'_>,
) -> Result<Portfolio, ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    let saved_id = extract_saved_portfolio_id(sel_in.saved_portfolio_id, sel_in.portfolio_key);
    let clean_group_id = sel_in.group_id.map(str::trim).filter(|s| !s.is_empty());
    if mode == "visitor"
        && (saved_id.is_some()
            || clean_group_id.is_some()
            || sel_in.portfolio_holdings.is_some()
            || sel_in.portfolio_name.is_some())
    {
        return Err(ApiError::forbidden(
            "Visitor mode does not support: saved_portfolio_id, group_id, portfolio_holdings, portfolio_name.",
        ));
    }
    if let Some(gid) = clean_group_id {
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            group_id: Some(gid.to_string()),
            include_proxies: true,
            ..Default::default()
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await?;
        return crate::wealth_service::risk_portfolio_from_valuation(&val, resolved.benchmark);
    }
    if let Some(id) = saved_id {
        let (portfolio, _key) = resolve_saved_portfolio_as_weights(state, id, None).await?;
        return Ok(portfolio);
    }
    let (portfolio, _key) = resolve_portfolio(
        sel_in.portfolio_key,
        sel_in.portfolio_name,
        sel_in.portfolio_holdings,
        mode,
    )?;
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
        FreeEngineSelector {
            portfolio_key: body.portfolio_key.as_deref(),
            saved_portfolio_id: body.saved_portfolio_id.as_deref(),
            group_id: body.group_id.as_deref(),
            portfolio_name: body.portfolio_name.as_deref(),
            portfolio_holdings: body.portfolio_holdings.as_ref(),
        },
    )
    .await?;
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
        FreeEngineSelector {
            portfolio_key: body.portfolio_key.as_deref(),
            saved_portfolio_id: body.saved_portfolio_id.as_deref(),
            group_id: body.group_id.as_deref(),
            portfolio_name: body.portfolio_name.as_deref(),
            portfolio_holdings: body.portfolio_holdings.as_ref(),
        },
    )
    .await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let handle = tokio::spawn(async move {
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

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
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
        FreeEngineSelector {
            portfolio_key: body.portfolio_key.as_deref(),
            saved_portfolio_id: body.saved_portfolio_id.as_deref(),
            group_id: body.group_id.as_deref(),
            portfolio_name: body.portfolio_name.as_deref(),
            portfolio_holdings: body.portfolio_holdings.as_ref(),
        },
    )
    .await?;
    let replay = compute_events_replay(&state.deps, &portfolio)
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
        FreeEngineSelector {
            portfolio_key: body.portfolio_key.as_deref(),
            saved_portfolio_id: body.saved_portfolio_id.as_deref(),
            group_id: body.group_id.as_deref(),
            portfolio_name: body.portfolio_name.as_deref(),
            portfolio_holdings: body.portfolio_holdings.as_ref(),
        },
    )
    .await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let handle = tokio::spawn(events_replay_worker(deps, portfolio, tx));

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
}

async fn resolve_stress_pack_portfolio(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &StressPackRequest,
) -> Result<Portfolio, ApiError> {
    // Tag access_mode for observability; stress pack is zero-LLM and open to visitors
    // on curated sample books only. Custom holdings, saved books, and benchmark overrides
    // require admin mode.
    let mode = state.access_mode(headers, Some(ctx));
    let saved_id = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    );
    let clean_group_id = body
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mode == "visitor"
        && (saved_id.is_some()
            || clean_group_id.is_some()
            || body.portfolio_holdings.is_some()
            || body.portfolio_name.is_some()
            || body.benchmark.is_some())
    {
        return Err(ApiError::forbidden(
            "Custom and saved portfolios require admin mode.",
        ));
    }
    if let Some(gid) = clean_group_id {
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            group_id: Some(gid.to_string()),
            include_proxies: true,
            ..Default::default()
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await?;
        return crate::wealth_service::risk_portfolio_from_valuation(&val, resolved.benchmark);
    }
    if let Some(id) = saved_id {
        let (portfolio, _key) = resolve_saved_portfolio_as_weights(state, id, None).await?;
        return Ok(portfolio);
    }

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
    let portfolio = resolve_stress_pack_portfolio(&state, &headers, &ctx, &body).await?;
    let effective_benchmark = body.benchmark.as_deref().or(portfolio.benchmark.as_deref());
    let response = compute_stress_pack(&state.deps, &portfolio, effective_benchmark)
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
    let portfolio = resolve_stress_pack_portfolio(&state, &headers, &ctx, &body).await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let benchmark = body.benchmark.or_else(|| portfolio.benchmark.clone());
    let handle = tokio::spawn(stress_pack_worker(deps, portfolio, benchmark, tx));

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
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
    let mode = state.access_mode(&headers, Some(&ctx));
    if let Some(as_of) = body.as_of_date {
        validate_market_date(as_of, latest_market_date())
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    }

    let saved_id = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    );
    if mode == "visitor"
        && (saved_id.is_some()
            || body.portfolio_holdings.is_some()
            || body.portfolio_name.is_some())
    {
        return Err(ApiError::forbidden(
            "Custom and saved portfolios require admin mode.",
        ));
    }

    let portfolio_ref: Option<Portfolio> = if body.exposures.is_none() {
        if let Some(id) = saved_id {
            let (p, _k) = resolve_saved_portfolio_as_weights(&state, id, body.as_of_date).await?;
            Some(p)
        } else if let Some(ref raw_holdings) = body.portfolio_holdings {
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
        body.as_of_date,
    )
    .await
    .map_err(map_free_engine_error)?;

    Ok(Json(result))
}

/// `POST /api/factors/complete-horizon-path` — zero-LLM multi-horizon macro completion,
/// dual plausibility, compounded path pricing, and path-consistent Conditional Shapley
/// (visitors may run curated sample books only; custom/saved books require admin mode).
pub async fn complete_horizon_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<HorizonPathRequest>,
) -> Result<Json<HorizonPathResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let mode = state.access_mode(&headers, Some(&ctx));
    if let Some(as_of) = body.as_of_date {
        validate_market_date(as_of, latest_market_date())
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    }

    let saved_id = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    );
    let group_id = body
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mode == "visitor"
        && (saved_id.is_some()
            || group_id.is_some()
            || body.portfolio_holdings.is_some()
            || body.portfolio_name.is_some()
            || body.benchmark.is_some())
    {
        return Err(ApiError::forbidden(
            "Custom and saved portfolios require admin mode.",
        ));
    }

    let mut mtm_nav_override: Option<f64> = body.portfolio_nav;
    let mut mtm_ccy_override: Option<String> = body.reporting_currency.clone();

    let (portfolio, portfolio_key): (Portfolio, String) = if let Some(gid) = group_id {
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            group_id: Some(gid.to_string()),
            reporting_currency: body.reporting_currency.clone(),
            as_of_date: body.as_of_date,
            include_proxies: true,
            ..Default::default()
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            &state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await?;
        mtm_nav_override = Some(val.modeled_capital());
        mtm_ccy_override = Some(val.reporting_currency.clone());
        let p = crate::wealth_service::risk_portfolio_from_valuation(&val, resolved.benchmark)?;
        (p, format!("group:{gid}"))
    } else if let Some(id) = saved_id {
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            portfolio_id: Some(id.to_string()),
            reporting_currency: body.reporting_currency.clone(),
            as_of_date: body.as_of_date,
            include_proxies: true,
            ..Default::default()
        };
        if let Ok((resolved, val)) = crate::wealth_service::evaluate_selector_mtm(
            &state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await
        {
            if let Ok(p) =
                crate::wealth_service::risk_portfolio_from_valuation(&val, resolved.benchmark)
            {
                let capital = val.modeled_capital();
                if capital.is_finite() && capital.abs() > 0.0 {
                    mtm_nav_override = Some(capital);
                    mtm_ccy_override = Some(val.reporting_currency.clone());
                }
                (p, format!("saved:{id}"))
            } else {
                resolve_saved_portfolio_as_weights(&state, id, body.as_of_date).await?
            }
        } else {
            resolve_saved_portfolio_as_weights(&state, id, body.as_of_date).await?
        }
    } else if let Some(ref raw_holdings) = body.portfolio_holdings {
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
        let p = Portfolio::new(
            name,
            "User-supplied portfolio",
            holdings,
            body.benchmark.clone(),
        )
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
        (p, "custom".to_string())
    } else {
        let key = body
            .portfolio_key
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("us_tech_growth");
        let samples = load_sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
        let Some(sample) = samples.get(key) else {
            return Err(ApiError::bad_request(format!(
                "Unknown sample portfolio: {key}"
            )));
        };
        (sample.clone(), key.to_string())
    };

    let source_mode = match body.source_mode.as_deref().map(str::trim) {
        Some("merged") => "merged",
        Some("llm") => "llm",
        _ => "sandbox",
    };
    let narrative_raw = body.narrative.as_deref().unwrap_or("");
    let narrative: String = narrative_raw.chars().take(4_000).collect();
    let macro_assumptions: Vec<String> = body
        .macro_assumptions
        .iter()
        .take(20)
        .map(|s| s.chars().take(400).collect())
        .collect();

    let effective_benchmark = body.benchmark.as_deref().or(portfolio.benchmark.as_deref());
    let mut resp = compute_horizon_path_free(
        &state.deps,
        &portfolio,
        &portfolio_key,
        &body.checkpoints,
        body.weight_mode,
        effective_benchmark,
        body.as_of_date,
        source_mode,
        &narrative,
        &macro_assumptions,
    )
    .await
    .map_err(map_free_engine_error)?;

    if mode != "visitor" {
        if let Some(nav) = mtm_nav_override.filter(|v| v.is_finite() && *v > 0.0) {
            resp.portfolio_nav = Some(nav);
            resp.reporting_currency = mtm_ccy_override.or_else(|| Some("USD".to_string()));
        }
    }

    Ok(Json(resp))
}

async fn resolve_optimize_engine_request(
    state: &AppState,
    body: PortfolioOptimizeRequest,
) -> Result<OptimizePortfolioEngineRequest, ApiError> {
    let as_of_date = match body.as_of_date.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map_err(|_| ApiError::unprocessable("as_of_date must be YYYY-MM-DD."))?;
            validate_market_date(parsed, latest_market_date())
                .map_err(|e| ApiError::unprocessable(e.to_string()))?;
            Some(parsed)
        }
        _ => None,
    };

    let mut inherited_nav: Option<f64> = None;
    let saved_id = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    );

    let (portfolio, portfolio_key): (Portfolio, String) = if let Some(id) = saved_id {
        let resolved = resolve_saved_portfolio(state, id).await?;
        if let Some(ref qtys) = resolved.position_quantities {
            let mark_date = as_of_date.unwrap_or_else(latest_market_date);
            let ccy = resolved.reporting_currency.as_deref().unwrap_or("USD");
            let marked = mark_book(qtys, mark_date, ccy, state.deps.market.as_ref())
                .await
                .map_err(map_free_engine_error)?;
            inherited_nav = Some(marked.nav);
            let p = Portfolio::new(
                resolved.record.name,
                resolved.record.description,
                marked.weights,
                resolved.record.benchmark,
            )
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
            (p, resolved.portfolio_key)
        } else {
            inherited_nav = resolved.default_nav;
            (resolved.portfolio, resolved.portfolio_key)
        }
    } else if let Some(ref raw_holdings) = body.portfolio_holdings {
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
        let p = Portfolio::new(
            name,
            "User-supplied portfolio",
            holdings,
            body.benchmark.clone(),
        )
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
        (p, "custom".to_string())
    } else {
        let key = body
            .portfolio_key
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("msci_world");
        let samples = load_sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
        let Some(sample) = samples.get(key) else {
            return Err(ApiError::bad_request(format!(
                "Unknown sample portfolio: {key}"
            )));
        };
        (sample.clone(), key.to_string())
    };

    let portfolio_nav = match body.portfolio_nav.or(inherited_nav) {
        Some(raw) => {
            let (v, errs) = validate_nav(raw);
            if !errs.is_empty() {
                return Err(ApiError::unprocessable_errors(errs));
            }
            Some(v)
        }
        None => None,
    };

    let benchmark = body
        .benchmark
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase())
        .or_else(|| portfolio.benchmark.clone());

    Ok(OptimizePortfolioEngineRequest {
        portfolio,
        portfolio_key,
        benchmark,
        portfolio_nav,
        as_of_date,
        goal: body.goal,
        book_mode: body.book_mode,
        candidate_tickers: body.candidate_tickers,
        max_weight: body.max_weight,
        min_weight: body.min_weight,
        max_gross_exposure: body.max_gross_exposure,
        max_turnover: body.max_turnover,
        min_position_weight: body.min_position_weight,
        transaction_cost_bps: body.transaction_cost_bps,
        risk_aversion: body.risk_aversion,
        factor_bounds: body.factor_bounds,
        ticker_bounds: body.ticker_bounds,
        locked_tickers: body.locked_tickers,
        excluded_tickers: body.excluded_tickers,
        max_stress_loss: body.max_stress_loss,
        stress_scenario_keys: body.stress_scenario_keys,
        custom_stress_shocks: body.custom_stress_shocks,
        views: body.views,
        include_frontier: body.include_frontier,
    })
}

/// `POST /api/portfolios/optimize` — admin-only zero-LLM factor-risk & stress-aware portfolio optimizer.
pub async fn optimize_portfolio_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<PortfolioOptimizeRequest>,
) -> Result<Json<PortfolioOptimizeResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio optimization")?;
    state.check_llm_limit(&ctx)?;

    let use_wealth_pipeline = body.group_id.is_some()
        || body.dynamic_group_id.is_some()
        || body.saved_portfolio_id.is_some()
        || !body.portfolio_ids.is_empty()
        || body.tag_filter.is_some()
        || !body.position_ids.is_empty()
        || body.snapshot_id.is_some()
        || body.include_proxies == Some(false)
        || body
            .portfolio_key
            .as_deref()
            .is_some_and(|k| k.starts_with("saved:") || k.starts_with("group:"))
        || body.household_constraints.is_some()
        || body.share_rounding_mode.is_some()
        || body.reporting_currency.is_some();

    if use_wealth_pipeline {
        let target_id = format!(
            "{}:{}",
            body.group_id
                .as_deref()
                .or(body.saved_portfolio_id.as_deref())
                .or(body.portfolio_key.as_deref())
                .unwrap_or("custom"),
            body.goal.as_str()
        );
        let resp =
            crate::wealth_service::run_wealth_optimization(&state, &body, &NoopProgress).await?;
        state
            .audit(
                "portfolio.optimize",
                "portfolio",
                Some(target_id),
                Some(&ctx),
            )
            .await;
        return Ok(Json(resp));
    }

    let req = resolve_optimize_engine_request(&state, body).await?;
    let target_id = format!("{}:{}", req.portfolio_key, req.goal.as_str());

    let mut resp = optimize_portfolio(&state.deps, &req, &NoopProgress)
        .await
        .map_err(map_free_engine_error)?;
    resp.portfolio_key = Some(req.portfolio_key.clone());
    resp.scope_kind = Some(if req.portfolio_key == "custom" {
        "custom".to_string()
    } else {
        "sample".to_string()
    });
    if resp.reporting_currency.is_none() {
        resp.reporting_currency = Some("USD".to_string());
    }

    state
        .audit(
            "portfolio.optimize",
            "portfolio",
            Some(target_id),
            Some(&ctx),
        )
        .await;

    Ok(Json(resp))
}

/// `POST /api/portfolios/optimize-stream` — admin-only SSE streaming variant of `/api/portfolios/optimize`.
pub async fn optimize_portfolio_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<PortfolioOptimizeRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.require_admin(&headers, Some(&ctx), "Portfolio optimization")?;
    state.check_llm_limit(&ctx)?;

    let use_wealth_pipeline = body.group_id.is_some()
        || body.dynamic_group_id.is_some()
        || body.saved_portfolio_id.is_some()
        || !body.portfolio_ids.is_empty()
        || body.tag_filter.is_some()
        || !body.position_ids.is_empty()
        || body.snapshot_id.is_some()
        || body.include_proxies == Some(false)
        || body
            .portfolio_key
            .as_deref()
            .is_some_and(|k| k.starts_with("saved:") || k.starts_with("group:"))
        || body.household_constraints.is_some()
        || body.share_rounding_mode.is_some()
        || body.reporting_currency.is_some();

    if use_wealth_pipeline {
        let (tx, rx) = sse_channel();
        let state_bg = state.clone();
        let ctx_bg = ctx.clone();
        let target_id = format!(
            "{}:{}",
            body.group_id
                .as_deref()
                .or(body.saved_portfolio_id.as_deref())
                .or(body.portfolio_key.as_deref())
                .unwrap_or("custom"),
            body.goal.as_str()
        );
        let handle = tokio::spawn(async move {
            let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
            match crate::wealth_service::run_wealth_optimization(&state_bg, &body, &sink).await {
                Ok(resp) => {
                    state_bg
                        .audit(
                            "portfolio.optimize",
                            "portfolio",
                            Some(target_id),
                            Some(&ctx_bg),
                        )
                        .await;
                    match serde_json::to_value(resp) {
                        Ok(val) => {
                            let _ = tx.send(SseEvent::Done { result: val }).await;
                        }
                        Err(err) => {
                            let _ = tx
                                .send(SseEvent::Error {
                                    message: format!("Failed to serialize optimizer result: {err}"),
                                    code: None,
                                })
                                .await;
                        }
                    }
                }
                Err(err) => {
                    let msg = err
                        .body
                        .get("detail")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Portfolio optimization failed.")
                        .to_string();
                    let _ = tx
                        .send(SseEvent::Error {
                            message: msg,
                            code: err.code,
                        })
                        .await;
                }
            }
        });
        return Ok(sse_response_from_rx_abort_on_drop(rx, handle));
    }

    let req = resolve_optimize_engine_request(&state, body).await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let state_bg = state.clone();
    let ctx_bg = ctx.clone();
    let target_id = format!("{}:{}", req.portfolio_key, req.goal.as_str());

    let handle = tokio::spawn(async move {
        let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
        match optimize_portfolio(&deps, &req, &sink).await {
            Ok(mut resp) => {
                resp.portfolio_key = Some(req.portfolio_key.clone());
                resp.scope_kind = Some(if req.portfolio_key == "custom" {
                    "custom".to_string()
                } else {
                    "sample".to_string()
                });
                if resp.reporting_currency.is_none() {
                    resp.reporting_currency = Some("USD".to_string());
                }
                state_bg
                    .audit(
                        "portfolio.optimize",
                        "portfolio",
                        Some(target_id),
                        Some(&ctx_bg),
                    )
                    .await;
                match serde_json::to_value(resp) {
                    Ok(val) => {
                        let _ = tx.send(SseEvent::Done { result: val }).await;
                    }
                    Err(err) => {
                        let _ = tx
                            .send(SseEvent::Error {
                                message: format!("Failed to serialize optimizer result: {err}"),
                                code: None,
                            })
                            .await;
                    }
                }
            }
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

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
}

/// `POST /api/portfolios/monte-carlo` — zero-LLM seeded portfolio Monte Carlo simulation (`nami-mc-v2`).
/// Visitors are strictly restricted to the 4 curated sample books (`num_paths <= 10,000`);
/// admins may simulate saved portfolios, groups, dynamic tag slices, custom weights, or CRN comparisons.
pub async fn monte_carlo_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<crate::monte_carlo_service::MonteCarloRequest>,
) -> Result<Json<nami_core::monte_carlo::MonteCarloResult>, ApiError> {
    let ctx = extract_context(ext);
    let is_admin = state.access_mode(&headers, Some(&ctx)) == "admin";
    if !is_admin && body.has_admin_only_selector() {
        return Err(ApiError::forbidden(
            "Custom, saved, and group portfolios require admin mode; visitors may simulate curated sample portfolios only.",
        ));
    }
    state.check_llm_limit(&ctx)?;

    let max_paths = (!is_admin).then_some(nami_core::monte_carlo::MONTE_CARLO_VISITOR_MAX_PATHS);
    let result = crate::monte_carlo_service::execute_monte_carlo(&state, &body, max_paths).await?;

    if is_admin {
        let target = format!(
            "{}:{}w:{}",
            result.portfolio_name,
            result.horizon_weeks,
            result.model.as_str()
        );
        state
            .audit(
                "portfolio.monte_carlo",
                "portfolio",
                Some(target),
                Some(&ctx),
            )
            .await;
    }

    Ok(Json(result))
}
