use std::sync::OnceLock;

use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use http::header::CACHE_CONTROL;
use http::{HeaderMap, HeaderValue};
use indexmap::IndexMap;
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::events::events_version;
use nami_core::hashing::default_regression_spec;
use nami_core::portfolio::{validate_nav, validate_quantities, Portfolio};
use nami_core::samples::{sample_scenario_by_key, SAMPLE_SCENARIOS};
use nami_core::schemas::{
    NarrativeDecompositionRequest, SampleScenarioResponse, ScenarioAdjustRequest,
    ScenarioReproducibility, ScenarioResult, ScenarioRunRequest, ScenarioRunResponse,
};
use nami_core::traits::{NoopProgress, ProgressSink};
use nami_core::universe::factor_universe_version;
use nami_core::{NAMI_ENGINE_VERSION, PROMPT_VERSION};
use nami_llm::{
    adjust_scenario_shocks, compute_narrative_shapley, compute_scenario_cache_key, run_scenario,
    AdjustScenarioRequest, RunScenarioRequest,
};

use crate::context::RequestContext;
use crate::errors::{map_adjust_error, map_run_error, ApiError, AppJson};
use crate::routes::{
    cached_analog_events, extract_context, resolve_portfolio, run_non_send_bridge,
    spawn_non_send_bridge,
};
use crate::security;
use crate::sse::{sse_channel, sse_response_from_rx, ChannelProgressSink, SseEvent};
use crate::state::AppState;

const PUBLIC_CACHE_300: &str = "public, max-age=300";
pub const MIN_SCENARIO_TEXT_CHARS: usize = 10;
pub const MAX_SCENARIO_TEXT_CHARS: usize = 2000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/scenarios/samples", get(sample_scenarios))
        .route("/api/scenarios/run", post(run_scenario_handler))
        .route("/api/scenarios/run-stream", post(run_scenario_stream))
        .route("/api/scenarios/adjust-shocks", post(adjust_shocks))
        .route(
            "/api/scenarios/adjust-shocks-stream",
            post(adjust_shocks_stream),
        )
        .route("/api/scenarios/decompose", post(decompose))
        .route("/api/scenarios/decompose-stream", post(decompose_stream))
}

fn cached_sample_scenarios() -> &'static Vec<SampleScenarioResponse> {
    static CACHE: OnceLock<Vec<SampleScenarioResponse>> = OnceLock::new();
    CACHE.get_or_init(|| {
        SAMPLE_SCENARIOS
            .iter()
            .map(|s| SampleScenarioResponse {
                key: s.key.to_string(),
                name: s.name.to_string(),
                text: s.text.to_string(),
            })
            .collect()
    })
}

/// `GET /api/scenarios/samples` — 9 curated sample stress scenarios.
pub async fn sample_scenarios() -> Response {
    let mut response = Json(cached_sample_scenarios()).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE_300));
    response
}

fn validate_scenario_text(text: &str) -> Result<String, ApiError> {
    let stripped = text.trim();
    let char_len = stripped.chars().count();
    if char_len < MIN_SCENARIO_TEXT_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Scenario text must be at least {MIN_SCENARIO_TEXT_CHARS} characters."
        )));
    }
    if char_len > MAX_SCENARIO_TEXT_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Scenario text must be {MAX_SCENARIO_TEXT_CHARS} characters or fewer."
        )));
    }
    Ok(stripped.to_string())
}

fn reject_visitor_admin_fields(body: &ScenarioRunRequest, mode: &str) -> Result<(), ApiError> {
    if mode != "visitor" {
        return Ok(());
    }
    let mut forbidden: Vec<&'static str> = Vec::new();
    if body.portfolio_holdings.is_some() {
        forbidden.push("portfolio_holdings");
    }
    if body.portfolio_name.is_some() {
        forbidden.push("portfolio_name");
    }
    if body.position_quantities.is_some() {
        forbidden.push("position_quantities");
    }
    if body.portfolio_nav.is_some() {
        forbidden.push("portfolio_nav");
    }
    if body.reporting_currency.is_some() {
        forbidden.push("reporting_currency");
    }
    if body.benchmark.is_some() {
        forbidden.push("benchmark");
    }
    if !forbidden.is_empty() {
        return Err(ApiError::forbidden(format!(
            "Visitor mode does not support: {}.",
            forbidden.join(", ")
        )));
    }
    Ok(())
}

fn resolve_scenario_text(body: &ScenarioRunRequest, mode: &str) -> Result<String, ApiError> {
    let text = body.scenario_text.as_deref().unwrap_or("").trim();
    if mode == "visitor" {
        if !text.is_empty() {
            return validate_scenario_text(text);
        }
        let Some(key) = body.sample_scenario_key.as_deref() else {
            return Err(ApiError::forbidden(
                "Visitor mode requires a sample scenario or custom scenario text.",
            ));
        };
        let Some(sample) = sample_scenario_by_key(key) else {
            return Err(ApiError::forbidden(
                "Visitor mode requires a sample scenario or custom scenario text.",
            ));
        };
        return validate_scenario_text(sample.text);
    }

    if !text.is_empty() {
        return validate_scenario_text(text);
    }
    if let Some(key) = body.sample_scenario_key.as_deref() {
        if let Some(sample) = sample_scenario_by_key(key) {
            return validate_scenario_text(sample.text);
        }
    }
    Err(ApiError::bad_request("Scenario text is required."))
}

fn resolve_as_of(body: &ScenarioRunRequest, mode: &str) -> Result<Option<NaiveDate>, ApiError> {
    let Some(as_of) = body.as_of_date else {
        return Ok(None);
    };
    if mode == "visitor" {
        return Err(ApiError::forbidden(
            "Visitor mode does not support backdated scenarios.",
        ));
    }
    if as_of > latest_market_date() {
        return Err(ApiError::unprocessable(
            "As-of date cannot be after the latest market close.",
        ));
    }
    Ok(Some(as_of))
}

struct ResolvedRunInputs {
    scenario_text: String,
    requested_as_of: Option<NaiveDate>,
    quantities: Option<IndexMap<String, f64>>,
    nav: Option<f64>,
    currency: Option<String>,
    portfolio: Portfolio,
    portfolio_key: String,
}

struct ResolvedMtmPortfolio {
    quantities: Option<IndexMap<String, f64>>,
    nav: Option<f64>,
    currency: Option<String>,
    portfolio: Portfolio,
    portfolio_key: String,
}

fn resolve_mtm_and_portfolio(
    body: &ScenarioRunRequest,
    mode: &str,
) -> Result<ResolvedMtmPortfolio, ApiError> {
    let has_mtm = body.position_quantities.is_some() || body.portfolio_nav.is_some();
    if has_mtm && mode == "visitor" {
        return Err(ApiError::forbidden("Mark-to-market requires admin mode."));
    }

    if let Some(ref raw_ccy) = body.reporting_currency {
        if !raw_ccy.trim().eq_ignore_ascii_case("USD") {
            return Err(ApiError::unprocessable(
                "Only USD reporting is supported in v1.",
            ));
        }
    }

    let currency = if has_mtm {
        let ccy = body
            .reporting_currency
            .as_deref()
            .unwrap_or("USD")
            .trim()
            .to_ascii_uppercase();
        if ccy != "USD" {
            return Err(ApiError::unprocessable(
                "Only USD reporting is supported in v1.",
            ));
        }
        Some(ccy)
    } else {
        None
    };

    if let Some(ref raw_qtys) = body.position_quantities {
        let (quantities, errors) = validate_quantities(raw_qtys);
        if !errors.is_empty() {
            return Err(ApiError::bad_request_errors(errors));
        }
        let total: f64 = quantities.values().sum();
        let provisional: IndexMap<String, f64> = quantities
            .iter()
            .map(|(t, &q)| (t.clone(), q / total))
            .collect();
        let name = body
            .portfolio_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Custom (MTM)")
            .to_string();
        let mtm_portfolio = Portfolio::new(
            name,
            "User mark-to-market portfolio (share quantities)",
            provisional,
            None,
        )
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
        return Ok(ResolvedMtmPortfolio {
            quantities: Some(quantities),
            nav: None,
            currency,
            portfolio: mtm_portfolio,
            portfolio_key: "custom".to_string(),
        });
    }

    let (portfolio, portfolio_key) = resolve_portfolio(
        body.portfolio_key.as_deref(),
        body.portfolio_name.as_deref(),
        body.portfolio_holdings.as_ref(),
        mode,
    )?;

    if let Some(raw_nav) = body.portfolio_nav {
        let (nav, nav_errors) = validate_nav(raw_nav);
        if !nav_errors.is_empty() {
            return Err(ApiError::unprocessable_errors(nav_errors));
        }
        return Ok(ResolvedMtmPortfolio {
            quantities: None,
            nav: Some(nav),
            currency,
            portfolio,
            portfolio_key,
        });
    }

    Ok(ResolvedMtmPortfolio {
        quantities: None,
        nav: None,
        currency: None,
        portfolio,
        portfolio_key,
    })
}

fn validate_and_resolve_run(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &ScenarioRunRequest,
) -> Result<ResolvedRunInputs, ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    reject_visitor_admin_fields(body, mode)?;
    let scenario_text = resolve_scenario_text(body, mode)?;
    let requested_as_of = resolve_as_of(body, mode)?;
    let mtm = resolve_mtm_and_portfolio(body, mode)?;

    let scenario_key = body
        .sample_scenario_key
        .as_deref()
        .filter(|k| sample_scenario_by_key(k).is_some())
        .or_else(|| {
            body.scenario_text
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .map(|_| "custom")
        });
    ctx.tag_run_dimensions(scenario_key, Some(mtm.portfolio_key.as_str()));

    Ok(ResolvedRunInputs {
        scenario_text,
        requested_as_of,
        quantities: mtm.quantities,
        nav: mtm.nav,
        currency: mtm.currency,
        portfolio: mtm.portfolio,
        portfolio_key: mtm.portfolio_key,
    })
}

pub fn build_reproducibility(
    config: &Config,
    result: &ScenarioResult,
    portfolio_key: &str,
    requested_as_of: NaiveDate,
    effective_as_of: NaiveDate,
) -> nami_core::errors::Result<ScenarioReproducibility> {
    Ok(ScenarioReproducibility {
        model_id: config.vertex_model_id.clone(),
        prompt_version: PROMPT_VERSION.to_string(),
        factor_universe_version: factor_universe_version().to_string(),
        events_version: events_version()?.to_string(),
        requested_as_of_date: requested_as_of,
        effective_as_of_date: effective_as_of,
        narrative_mode: result.narrative_mode,
        beta_lookback_weeks: config.beta_lookback_weeks,
        ridge_alpha: config.ridge_alpha,
        regression_spec: Some(default_regression_spec(
            config.beta_lookback_weeks,
            config.ridge_alpha,
        )),
        selected_event_ids: result.selected_event_ids.clone(),
        portfolio_holdings: result.portfolio_holdings.clone(),
        portfolio_key: portfolio_key.to_string(),
        market_data_source: "yfinance".to_string(),
        nami_engine_version: NAMI_ENGINE_VERSION.to_string(),
        portfolio_nav: result.portfolio_nav,
        reporting_currency: result.reporting_currency.clone(),
        position_quantities: result.position_quantities.clone(),
        position_values: result.position_values.clone(),
        mark_prices: result.mark_prices.clone(),
        price_date_by_ticker: result.price_date_by_ticker.clone(),
        fx_rates: result.fx_rates.clone(),
        fx_date_by_currency: result.fx_date_by_currency.clone(),
    })
}

/// Minimal `ProgressSink` for non-streaming `/api/scenarios/run` so `cache_hit`
/// still populates `RequestContext` for structured `nami.access` logs.
struct CacheHitContextSink {
    ctx: RequestContext,
}

impl ProgressSink for CacheHitContextSink {
    fn stage(&self, _stage: &str, _status: &str) {}

    fn cache_hit(&self, hit: bool) {
        self.ctx.tag_cache_hit(hit);
    }
}

/// `POST /api/scenarios/run` — blocking scenario execution with single-flight deduplication,
/// cache lookup, daily budget & run-cap metering, and full reproducibility metadata.
pub async fn run_scenario_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ScenarioRunRequest>,
) -> Result<Json<ScenarioRunResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let resolved = validate_and_resolve_run(&state, &headers, &ctx, &body)?;

    let (gemini, _telemetry) = state.metered_gemini().await?;

    let flight_key = compute_scenario_cache_key(
        &resolved.scenario_text,
        &resolved.portfolio_key,
        &resolved.portfolio.holdings,
        &state.config,
        resolved.requested_as_of,
        resolved.quantities.as_ref(),
        None,
        body.language,
    )
    .map_err(map_run_error)?;

    let run_req = RunScenarioRequest {
        scenario_text: resolved.scenario_text.clone(),
        portfolio: resolved.portfolio.clone(),
        portfolio_key: resolved.portfolio_key.clone(),
        market_date: resolved.requested_as_of,
        position_quantities: resolved.quantities.clone(),
        portfolio_nav: resolved.nav,
        reporting_currency: resolved.currency.clone(),
        benchmark: body.benchmark.clone(),
        pinned_event_ids: None,
        language: body.language,
        skip_cache: false,
    };

    let deps = state.deps.clone();
    let flight_key_for_run = flight_key.clone();
    let progress = CacheHitContextSink { ctx };
    let result = run_non_send_bridge(move || async move {
        let _guard = deps.single_flight.acquire(&flight_key_for_run).await;
        run_scenario(&deps, &gemini, &run_req, &progress).await
    })
    .await
    .map_err(map_run_error)?;

    let cache_key = compute_scenario_cache_key(
        &resolved.scenario_text,
        &resolved.portfolio_key,
        &resolved.portfolio.holdings,
        &state.config,
        Some(result.market_date),
        resolved.quantities.as_ref(),
        None,
        body.language,
    )
    .map_err(map_run_error)?;

    let reproducibility = build_reproducibility(
        &state.config,
        &result,
        &resolved.portfolio_key,
        result.requested_as_of_date.unwrap_or(result.market_date),
        result.market_date,
    )
    .map_err(map_run_error)?;

    let analog_events = cached_analog_events().map_err(map_run_error)?.clone();

    Ok(Json(ScenarioRunResponse {
        result,
        analog_events,
        cache_key: Some(cache_key),
        reproducibility: Some(reproducibility),
    }))
}

/// `POST /api/scenarios/run-stream` — SSE streaming variant of `/api/scenarios/run`.
pub async fn run_scenario_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ScenarioRunRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let resolved = validate_and_resolve_run(&state, &headers, &ctx, &body)?;
    let (gemini, _telemetry) = state.metered_gemini().await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let config = state.config.clone();
    let language = body.language;
    let benchmark = body.benchmark.clone();

    spawn_non_send_bridge(move || async move {
        let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
        let outcome: nami_core::errors::Result<ScenarioRunResponse> = async {
            let flight_key = compute_scenario_cache_key(
                &resolved.scenario_text,
                &resolved.portfolio_key,
                &resolved.portfolio.holdings,
                &config,
                resolved.requested_as_of,
                resolved.quantities.as_ref(),
                None,
                language,
            )?;

            let run_req = RunScenarioRequest {
                scenario_text: resolved.scenario_text.clone(),
                portfolio: resolved.portfolio.clone(),
                portfolio_key: resolved.portfolio_key.clone(),
                market_date: resolved.requested_as_of,
                position_quantities: resolved.quantities.clone(),
                portfolio_nav: resolved.nav,
                reporting_currency: resolved.currency.clone(),
                benchmark,
                pinned_event_ids: None,
                language,
                skip_cache: false,
            };

            let result = {
                let _guard = deps.single_flight.acquire(&flight_key).await;
                run_scenario(&deps, &gemini, &run_req, &sink).await?
            };

            let cache_key = if resolved.requested_as_of == Some(result.market_date) {
                flight_key
            } else {
                compute_scenario_cache_key(
                    &resolved.scenario_text,
                    &resolved.portfolio_key,
                    &resolved.portfolio.holdings,
                    &config,
                    Some(result.market_date),
                    resolved.quantities.as_ref(),
                    None,
                    language,
                )?
            };

            let reproducibility = build_reproducibility(
                &config,
                &result,
                &resolved.portfolio_key,
                result.requested_as_of_date.unwrap_or(result.market_date),
                result.market_date,
            )?;

            Ok(ScenarioRunResponse {
                result,
                analog_events: cached_analog_events()?.clone(),
                cache_key: Some(cache_key),
                reproducibility: Some(reproducibility),
            })
        }
        .await;

        match outcome {
            Ok(resp) => match serde_json::to_value(resp) {
                Ok(result) => {
                    let _ = tx.send(SseEvent::Done { result }).await;
                }
                Err(err) => {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: format!("Failed to serialize scenario response: {err}"),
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

fn validate_adjust_preconditions(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &ScenarioAdjustRequest,
) -> Result<(), ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    if !security::can_use_free_text_scenario(mode) {
        return Err(ApiError::forbidden("Shock adjustment requires admin mode."));
    }
    if body.overrides.is_some() == body.adjustment_text.is_some() {
        return Err(ApiError::bad_request(
            "Exactly one of `overrides` or `adjustment_text` must be set.",
        ));
    }
    Ok(())
}

/// `POST /api/scenarios/adjust-shocks` — admin-only manual or LLM-assisted shock edit
/// against a cached canonical scenario key.
pub async fn adjust_shocks(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ScenarioAdjustRequest>,
) -> Result<Json<ScenarioRunResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    validate_adjust_preconditions(&state, &headers, &ctx, &body)?;

    let (gemini, _telemetry) = state.metered_gemini().await?;
    let adj_req = AdjustScenarioRequest {
        cache_key: body.cache_key.clone(),
        overrides: body.overrides,
        adjustment_text: body.adjustment_text,
        benchmark: body.benchmark,
    };

    let result = adjust_scenario_shocks(&state.deps, &gemini, &adj_req)
        .await
        .map_err(map_adjust_error)?;

    let analog_events = cached_analog_events().map_err(map_adjust_error)?.clone();
    Ok(Json(ScenarioRunResponse {
        result,
        analog_events,
        cache_key: Some(body.cache_key),
        reproducibility: None,
    }))
}

/// `POST /api/scenarios/adjust-shocks-stream` — SSE streaming variant of `/api/scenarios/adjust-shocks`.
pub async fn adjust_shocks_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<ScenarioAdjustRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    validate_adjust_preconditions(&state, &headers, &ctx, &body)?;
    let (gemini, _telemetry) = state.metered_gemini().await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let cache_key = body.cache_key.clone();
    let adj_req = AdjustScenarioRequest {
        cache_key: body.cache_key,
        overrides: body.overrides,
        adjustment_text: body.adjustment_text,
        benchmark: body.benchmark,
    };

    tokio::spawn(async move {
        let _ = tx
            .send(SseEvent::Stage {
                stage: "adjust".to_string(),
                status: "start".to_string(),
            })
            .await;
        match adjust_scenario_shocks(&deps, &gemini, &adj_req).await {
            Ok(result) => match cached_analog_events() {
                Ok(analogs) => {
                    let resp = ScenarioRunResponse {
                        result,
                        analog_events: analogs.clone(),
                        cache_key: Some(cache_key),
                        reproducibility: None,
                    };
                    match serde_json::to_value(resp) {
                        Ok(val) => {
                            let _ = tx.send(SseEvent::Done { result: val }).await;
                        }
                        Err(err) => {
                            let _ = tx
                                .send(SseEvent::Error {
                                    message: format!(
                                        "Failed to serialize adjusted response: {err}"
                                    ),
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
                            code: err.adjust_sse_error_code(),
                        })
                        .await;
                }
            },
            Err(err) => {
                let _ = tx
                    .send(SseEvent::Error {
                        message: err.to_string(),
                        code: err.adjust_sse_error_code(),
                    })
                    .await;
            }
        }
    });

    Ok(sse_response_from_rx(rx))
}

fn require_decompose_admin(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
) -> Result<(), ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    if !security::can_use_narrative_decomposition(mode) {
        return Err(ApiError::forbidden(
            "Narrative decomposition requires admin mode.",
        ));
    }
    Ok(())
}

/// `POST /api/scenarios/decompose` — admin-only exact narrative-Shapley decomposition.
pub async fn decompose(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<NarrativeDecompositionRequest>,
) -> Result<Json<ScenarioRunResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    require_decompose_admin(&state, &headers, &ctx)?;

    let (gemini, _telemetry) = state.metered_gemini().await?;
    let deps = state.deps.clone();
    let source_result = body.result;
    let market_date = source_result.market_date;
    let result = run_non_send_bridge(move || async move {
        compute_narrative_shapley(
            &deps,
            &gemini,
            &source_result,
            market_date,
            &NoopProgress,
            None,
        )
        .await
    })
    .await
    .map_err(map_run_error)?;

    let analog_events = cached_analog_events().map_err(map_run_error)?.clone();
    Ok(Json(ScenarioRunResponse {
        result,
        analog_events,
        cache_key: None,
        reproducibility: None,
    }))
}

/// `POST /api/scenarios/decompose-stream` — SSE streaming variant emitting `subset` progress frames.
pub async fn decompose_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<NarrativeDecompositionRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    require_decompose_admin(&state, &headers, &ctx)?;
    let (gemini, _telemetry) = state.metered_gemini().await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let source_result = body.result;

    spawn_non_send_bridge(move || async move {
        let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
        let market_date = source_result.market_date;
        match compute_narrative_shapley(&deps, &gemini, &source_result, market_date, &sink, None)
            .await
        {
            Ok(result) => match cached_analog_events() {
                Ok(analogs) => {
                    let resp = ScenarioRunResponse {
                        result,
                        analog_events: analogs.clone(),
                        cache_key: None,
                        reproducibility: None,
                    };
                    match serde_json::to_value(resp) {
                        Ok(val) => {
                            let _ = tx.send(SseEvent::Done { result: val }).await;
                        }
                        Err(err) => {
                            let _ = tx
                                .send(SseEvent::Error {
                                    message: format!("Failed to serialize decomposition: {err}"),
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
