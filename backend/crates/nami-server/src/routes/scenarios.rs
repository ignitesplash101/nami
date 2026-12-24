use std::sync::{Arc, OnceLock};

use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use http::header::CACHE_CONTROL;
use http::{HeaderMap, HeaderValue};
use indexmap::IndexMap;
use nami_core::calendar::{latest_market_date, validate_market_date};
use nami_core::config::Config;
use nami_core::events::events_version;
use nami_core::hashing::default_regression_spec;
use nami_core::portfolio::{validate_nav, validate_quantities, Portfolio};
use nami_core::samples::{sample_scenario_by_key, SAMPLE_SCENARIOS};
use nami_core::schemas::{
    HorizonPathResponse, HorizonScenarioRunRequest, NarrativeDecompositionRequest, NarrativeMode,
    SampleScenarioResponse, ScenarioAdjustRequest, ScenarioExecutionMode, ScenarioReproducibility,
    ScenarioResult, ScenarioRunRequest, ScenarioRunResponse,
};
use nami_core::traits::{NoopProgress, ProgressSink, ZeroCallGuardTransport};
use nami_core::universe::factor_universe_version;
use nami_core::{NAMI_ENGINE_VERSION, PROMPT_VERSION};
use nami_llm::{
    adjust_scenario_shocks, compute_deterministic_preset_cache_key, compute_narrative_shapley,
    compute_scenario_cache_key, default_tactical_horizons, run_deterministic_preset_scenario,
    run_horizon_scenario, run_scenario, AdjustScenarioRequest, GeminiService,
    RunDeterministicPresetRequest, RunHorizonScenarioRequest, RunScenarioRequest,
};

use crate::context::RequestContext;
use crate::errors::{map_adjust_error, map_run_error, ApiError, AppJson};
use crate::routes::{
    cached_analog_events, extract_context, extract_saved_portfolio_id, resolve_portfolio,
    resolve_saved_portfolio, resolve_saved_portfolio_as_weights,
};
use crate::security;
use crate::sse::{
    sse_channel, sse_response_from_rx, sse_response_from_rx_abort_on_drop, ChannelProgressSink,
    SseEvent,
};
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
        .route("/api/scenarios/horizon-path", post(horizon_path_handler))
        .route(
            "/api/scenarios/horizon-path-stream",
            post(horizon_path_stream),
        )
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
    if extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    )
    .is_some()
    {
        forbidden.push("saved_portfolio_id");
    }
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
    if body.group_id.is_some() {
        forbidden.push("group_id");
    }
    if body.privacy_mode {
        forbidden.push("privacy_mode");
    }
    if !forbidden.is_empty() {
        return Err(ApiError::forbidden(format!(
            "Visitor mode does not support: {}.",
            forbidden.join(", ")
        )));
    }
    Ok(())
}

/// Prompts carry only tickers and rounded weights; privacy mode also keeps the book's name out
/// of the stored result. Visitors only run public samples, so the default is the owner's.
pub(crate) fn effective_privacy_mode(state: &AppState, mode: &str, requested: bool) -> bool {
    requested || (mode == "admin" && state.config.default_privacy_mode)
}

fn resolve_scenario_text(body: &ScenarioRunRequest, mode: &str) -> Result<String, ApiError> {
    if body.execution_mode == ScenarioExecutionMode::DeterministicPreset {
        let Some(key) = body.sample_scenario_key.as_deref() else {
            return Err(ApiError::unprocessable(
                "Deterministic fixed-shock replay ($0 / no AI) requires selecting a curated preset scenario. Choose a preset or switch to an explicit AI-grounded run for custom text.",
            ));
        };
        let Some(sample) = sample_scenario_by_key(key) else {
            return Err(ApiError::unprocessable(format!(
                "Unknown deterministic preset '{key}'. Select a curated preset or run an explicit AI-grounded scenario."
            )));
        };
        return validate_scenario_text(sample.text);
    }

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
    validate_market_date(as_of, latest_market_date())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    Ok(Some(as_of))
}

struct ResolvedRunInputs {
    scenario_text: String,
    requested_as_of: Option<NaiveDate>,
    quantities: Option<IndexMap<String, f64>>,
    nav: Option<f64>,
    currency: Option<String>,
    benchmark: Option<String>,
    portfolio: Portfolio,
    portfolio_key: String,
}

struct ResolvedMtmPortfolio {
    quantities: Option<IndexMap<String, f64>>,
    nav: Option<f64>,
    currency: Option<String>,
    benchmark: Option<String>,
    portfolio: Portfolio,
    portfolio_key: String,
}

async fn resolve_mtm_and_portfolio(
    state: &AppState,
    body: &ScenarioRunRequest,
    mode: &str,
) -> Result<ResolvedMtmPortfolio, ApiError> {
    let has_mtm = body.position_quantities.is_some() || body.portfolio_nav.is_some();
    if has_mtm && mode == "visitor" {
        return Err(ApiError::forbidden("Mark-to-market requires admin mode."));
    }

    if let Some(ref raw_ccy) = body.reporting_currency {
        let up = raw_ccy.trim().to_ascii_uppercase();
        if !nami_data::SUPPORTED_CURRENCIES.contains(&up.as_str()) {
            return Err(ApiError::unprocessable(format!(
                "Unsupported reporting currency '{up}'."
            )));
        }
    }

    let effective_privacy_mode = effective_privacy_mode(state, mode, body.privacy_mode);
    if let Some(gid) = body
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if mode == "visitor" {
            return Err(ApiError::forbidden("Portfolio groups require admin mode."));
        }
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            group_id: Some(gid.to_string()),
            reporting_currency: body.reporting_currency.clone(),
            as_of_date: body.as_of_date,
            include_proxies: true,
            ..Default::default()
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await?;
        let mut p = crate::wealth_service::risk_portfolio_from_valuation(
            &val,
            body.benchmark.clone().or(resolved.benchmark),
        )?;
        if effective_privacy_mode {
            p.name = "Private Portfolio".to_string();
            p.description = "Anonymized portfolio weights".to_string();
        }
        return Ok(ResolvedMtmPortfolio {
            quantities: None,
            nav: Some(val.modeled_capital()),
            currency: Some(val.reporting_currency),
            benchmark: p.benchmark.clone(),
            portfolio: p,
            portfolio_key: format!("group:{gid}"),
        });
    }

    if let Some(saved_id) = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    ) {
        if mode == "visitor" {
            return Err(ApiError::forbidden("Saved portfolios require admin mode."));
        }
        // Multi-asset saved portfolios storing structured `positions` (Phase 70+) are valued via
        // the shared MTM engine so both metered AI runs and deterministic fixed-shock replays work
        // identically to groups and horizons without requiring legacy `position_quantities`.
        if let Some(rec) = state
            .store
            .get_portfolio(saved_id)
            .await
            .map_err(crate::routes::map_store_error)?
        {
            if !rec.positions.is_empty() {
                let sel = nami_core::wealth::UnifiedPortfolioSelector {
                    portfolio_id: Some(rec.id.clone()),
                    reporting_currency: body
                        .reporting_currency
                        .clone()
                        .or_else(|| rec.reporting_currency.clone()),
                    as_of_date: body.as_of_date,
                    include_proxies: true,
                    ..Default::default()
                };
                let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
                    state,
                    &sel,
                    std::collections::HashMap::new(),
                )
                .await?;
                let mut p =
                    crate::wealth_service::risk_portfolio_from_valuation(&val, resolved.benchmark)?;
                if let Some(bm) = body.benchmark.clone() {
                    p.benchmark = Some(bm);
                }
                if effective_privacy_mode {
                    p.name = "Portfolio (Private)".to_string();
                    p.description.clear();
                }
                return Ok(ResolvedMtmPortfolio {
                    quantities: None,
                    nav: Some(val.modeled_capital()),
                    currency: Some(val.reporting_currency),
                    benchmark: p.benchmark.clone(),
                    portfolio: p,
                    portfolio_key: format!("saved:{}", rec.id),
                });
            }
        }
        let mut saved = resolve_saved_portfolio(state, saved_id).await?;
        if effective_privacy_mode {
            saved.portfolio.name = "Portfolio (Private)".to_string();
            saved.portfolio.description.clear();
        }
        let benchmark = body
            .benchmark
            .clone()
            .or_else(|| saved.portfolio.benchmark.clone());
        if let Some(qtys) = saved.position_quantities {
            let ccy = body
                .reporting_currency
                .clone()
                .or_else(|| saved.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string());
            return Ok(ResolvedMtmPortfolio {
                quantities: Some(qtys),
                nav: None,
                currency: Some(ccy),
                benchmark,
                portfolio: saved.portfolio,
                portfolio_key: saved.portfolio_key,
            });
        }
        let nav = match body.portfolio_nav.or(saved.default_nav) {
            Some(raw_nav) => {
                let (valid_nav, nav_errors) = validate_nav(raw_nav);
                if !nav_errors.is_empty() {
                    return Err(ApiError::unprocessable_errors(nav_errors));
                }
                Some(valid_nav)
            }
            None => None,
        };
        let currency = if nav.is_some() {
            Some(
                body.reporting_currency
                    .clone()
                    .or_else(|| saved.reporting_currency.clone())
                    .unwrap_or_else(|| "USD".to_string()),
            )
        } else {
            None
        };
        return Ok(ResolvedMtmPortfolio {
            quantities: None,
            nav,
            currency,
            benchmark,
            portfolio: saved.portfolio,
            portfolio_key: saved.portfolio_key,
        });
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
        let name = if effective_privacy_mode {
            "Portfolio (Private)".to_string()
        } else {
            body.portfolio_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("Custom (MTM)")
                .to_string()
        };
        let desc = if effective_privacy_mode {
            ""
        } else {
            "User mark-to-market portfolio (share quantities)"
        };
        let mtm_portfolio = Portfolio::new(name, desc, provisional, None)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        return Ok(ResolvedMtmPortfolio {
            quantities: Some(quantities),
            nav: None,
            currency,
            benchmark: body.benchmark.clone(),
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
            benchmark: body.benchmark.clone(),
            portfolio,
            portfolio_key,
        });
    }

    Ok(ResolvedMtmPortfolio {
        quantities: None,
        nav: None,
        currency: None,
        benchmark: body.benchmark.clone(),
        portfolio,
        portfolio_key,
    })
}

async fn validate_and_resolve_run(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &ScenarioRunRequest,
) -> Result<ResolvedRunInputs, ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    reject_visitor_admin_fields(body, mode)?;
    let scenario_text = resolve_scenario_text(body, mode)?;
    let requested_as_of = resolve_as_of(body, mode)?;
    let mtm = resolve_mtm_and_portfolio(state, body, mode).await?;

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
        benchmark: mtm.benchmark,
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
        model_id: if result.narrative_mode == NarrativeMode::DeterministicPreset {
            "deterministic-fixed-shock".to_string()
        } else {
            config.vertex_model_id.clone()
        },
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
        privacy_mode: false,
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
    let resolved = validate_and_resolve_run(&state, &headers, &ctx, &body).await?;
    let mode = state.access_mode(&headers, Some(&ctx));
    let privacy_mode = effective_privacy_mode(&state, mode, body.privacy_mode);

    if body.execution_mode == ScenarioExecutionMode::DeterministicPreset {
        let preset_key = body.sample_scenario_key.clone().ok_or_else(|| {
            ApiError::unprocessable(
                "Deterministic fixed-shock replay requires a curated sample_scenario_key.",
            )
        })?;
        let flight_key = compute_deterministic_preset_cache_key(
            &preset_key,
            &resolved.portfolio_key,
            &resolved.portfolio.holdings,
            &state.config,
            resolved.requested_as_of,
            resolved.quantities.as_ref(),
            body.language,
        )
        .map_err(map_run_error)?;
        let det_req = RunDeterministicPresetRequest {
            sample_scenario_key: preset_key.clone(),
            portfolio: resolved.portfolio.clone(),
            portfolio_key: resolved.portfolio_key.clone(),
            market_date: resolved.requested_as_of,
            position_quantities: resolved.quantities.clone(),
            portfolio_nav: resolved.nav,
            reporting_currency: resolved.currency.clone(),
            benchmark: resolved.benchmark.clone(),
            language: body.language,
            skip_cache: false,
        };
        let progress = CacheHitContextSink { ctx };
        let result = {
            let _guard = state.deps.single_flight.acquire(&flight_key).await;
            run_deterministic_preset_scenario(&state.deps, &det_req, &progress).await
        }
        .map_err(map_run_error)?;
        let cache_key = compute_deterministic_preset_cache_key(
            &preset_key,
            &resolved.portfolio_key,
            &resolved.portfolio.holdings,
            &state.config,
            Some(result.market_date),
            resolved.quantities.as_ref(),
            body.language,
        )
        .map_err(map_run_error)?;
        let mut reproducibility = build_reproducibility(
            &state.config,
            &result,
            &resolved.portfolio_key,
            result.requested_as_of_date.unwrap_or(result.market_date),
            result.market_date,
        )
        .map_err(map_run_error)?;
        reproducibility.privacy_mode = privacy_mode;
        let analog_events = cached_analog_events().map_err(map_run_error)?.clone();
        return Ok(Json(ScenarioRunResponse {
            result,
            analog_events,
            cache_key: Some(cache_key),
            reproducibility: Some(reproducibility),
        }));
    }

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
        benchmark: resolved.benchmark.clone(),
        pinned_event_ids: None,
        language: body.language,
        skip_cache: false,
    };

    let progress = CacheHitContextSink { ctx };
    let result = {
        let _guard = state.deps.single_flight.acquire(&flight_key).await;
        run_scenario(&state.deps, &gemini, &run_req, &progress).await
    }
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

    let mut reproducibility = build_reproducibility(
        &state.config,
        &result,
        &resolved.portfolio_key,
        result.requested_as_of_date.unwrap_or(result.market_date),
        result.market_date,
    )
    .map_err(map_run_error)?;
    reproducibility.privacy_mode = privacy_mode;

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
    let resolved = validate_and_resolve_run(&state, &headers, &ctx, &body).await?;
    let mode = state.access_mode(&headers, Some(&ctx));
    let privacy_mode = effective_privacy_mode(&state, mode, body.privacy_mode);

    if body.execution_mode == ScenarioExecutionMode::DeterministicPreset {
        let preset_key = body.sample_scenario_key.clone().ok_or_else(|| {
            ApiError::unprocessable(
                "Deterministic fixed-shock replay requires a curated sample_scenario_key.",
            )
        })?;
        let (tx, rx) = sse_channel();
        let deps = state.deps.clone();
        let config = state.config.clone();
        let language = body.language;
        let benchmark = resolved.benchmark.clone();

        tokio::spawn(async move {
            let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
            let outcome: nami_core::errors::Result<ScenarioRunResponse> = async {
                let flight_key = compute_deterministic_preset_cache_key(
                    &preset_key,
                    &resolved.portfolio_key,
                    &resolved.portfolio.holdings,
                    &config,
                    resolved.requested_as_of,
                    resolved.quantities.as_ref(),
                    language,
                )?;
                let det_req = RunDeterministicPresetRequest {
                    sample_scenario_key: preset_key.clone(),
                    portfolio: resolved.portfolio.clone(),
                    portfolio_key: resolved.portfolio_key.clone(),
                    market_date: resolved.requested_as_of,
                    position_quantities: resolved.quantities.clone(),
                    portfolio_nav: resolved.nav,
                    reporting_currency: resolved.currency.clone(),
                    benchmark,
                    language,
                    skip_cache: false,
                };
                let result = {
                    let _guard = deps.single_flight.acquire(&flight_key).await;
                    run_deterministic_preset_scenario(&deps, &det_req, &sink).await?
                };
                let cache_key = if resolved.requested_as_of == Some(result.market_date) {
                    flight_key
                } else {
                    compute_deterministic_preset_cache_key(
                        &preset_key,
                        &resolved.portfolio_key,
                        &resolved.portfolio.holdings,
                        &config,
                        Some(result.market_date),
                        resolved.quantities.as_ref(),
                        language,
                    )?
                };
                let mut reproducibility = build_reproducibility(
                    &config,
                    &result,
                    &resolved.portfolio_key,
                    result.requested_as_of_date.unwrap_or(result.market_date),
                    result.market_date,
                )?;
                reproducibility.privacy_mode = privacy_mode;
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

        return Ok(sse_response_from_rx(rx));
    }

    let (gemini, _telemetry) = state.metered_gemini().await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let config = state.config.clone();
    let language = body.language;
    let benchmark = resolved.benchmark.clone();

    tokio::spawn(async move {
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

            let mut reproducibility = build_reproducibility(
                &config,
                &result,
                &resolved.portfolio_key,
                result.requested_as_of_date.unwrap_or(result.market_date),
                result.market_date,
            )?;
            reproducibility.privacy_mode = privacy_mode;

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

    let gemini = if body
        .adjustment_text
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        state.metered_gemini().await?.0
    } else {
        GeminiService::new(Arc::new(ZeroCallGuardTransport), &state.config)
    };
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
    let gemini = if body
        .adjustment_text
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        state.metered_gemini().await?.0
    } else {
        GeminiService::new(Arc::new(ZeroCallGuardTransport), &state.config)
    };

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let cache_key = body.cache_key.clone();
    let adj_req = AdjustScenarioRequest {
        cache_key: body.cache_key,
        overrides: body.overrides,
        adjustment_text: body.adjustment_text,
        benchmark: body.benchmark,
    };

    let handle = tokio::spawn(async move {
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

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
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
    let source_result = body.result;
    let market_date = validate_market_date(source_result.market_date, latest_market_date())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let result = compute_narrative_shapley(
        &state.deps,
        &gemini,
        &source_result,
        market_date,
        &NoopProgress,
        None,
    )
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
    let market_date = validate_market_date(source_result.market_date, latest_market_date())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let handle = tokio::spawn(async move {
        let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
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

    Ok(sse_response_from_rx_abort_on_drop(rx, handle))
}

struct ResolvedHorizonRun {
    req: RunHorizonScenarioRequest,
    sample_tag: Option<String>,
    mtm_nav: Option<f64>,
    mtm_currency: Option<String>,
    real_portfolio_name: String,
}

async fn resolve_horizon_run_inputs(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    body: &HorizonScenarioRunRequest,
) -> Result<ResolvedHorizonRun, ApiError> {
    let mode = state.access_mode(headers, Some(ctx));
    let saved_id = extract_saved_portfolio_id(
        body.saved_portfolio_id.as_deref(),
        body.portfolio_key.as_deref(),
    );
    let group_id = body
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mode == "visitor" {
        let mut forbidden: Vec<&'static str> = Vec::new();
        if saved_id.is_some() {
            forbidden.push("saved_portfolio_id");
        }
        if group_id.is_some() {
            forbidden.push("group_id");
        }
        if body.portfolio_holdings.is_some() {
            forbidden.push("portfolio_holdings");
        }
        if body.portfolio_name.is_some() {
            forbidden.push("portfolio_name");
        }
        if body.benchmark.is_some() {
            forbidden.push("benchmark");
        }
        if body.as_of_date.is_some() {
            forbidden.push("as_of_date");
        }
        if body.privacy_mode {
            forbidden.push("privacy_mode");
        }
        if !forbidden.is_empty() {
            return Err(ApiError::forbidden(format!(
                "Visitor mode does not support: {}.",
                forbidden.join(", ")
            )));
        }
    }

    if let Some(as_of) = body.as_of_date {
        validate_market_date(as_of, latest_market_date())
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    }

    let raw_text = body.scenario_text.as_deref().unwrap_or("").trim();
    let scenario_text = if !raw_text.is_empty() {
        validate_scenario_text(raw_text)?
    } else if let Some(key) = body.sample_scenario_key.as_deref() {
        let Some(sample) = sample_scenario_by_key(key) else {
            return Err(ApiError::bad_request(format!(
                "Unknown sample scenario: {key}"
            )));
        };
        validate_scenario_text(sample.text)?
    } else {
        return Err(ApiError::bad_request("Scenario text is required."));
    };

    let mut mtm_nav = body.portfolio_nav;
    let mut mtm_currency = body.reporting_currency.clone();

    let (mut portfolio, portfolio_key) = if let Some(gid) = group_id {
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            group_id: Some(gid.to_string()),
            reporting_currency: body.reporting_currency.clone(),
            as_of_date: body.as_of_date,
            include_proxies: true,
            ..Default::default()
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await?;
        mtm_nav = Some(val.modeled_capital());
        mtm_currency = Some(val.reporting_currency.clone());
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
            state,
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
                    mtm_nav = Some(capital);
                    mtm_currency = Some(val.reporting_currency.clone());
                }
                (p, format!("saved:{id}"))
            } else {
                resolve_saved_portfolio_as_weights(state, id, body.as_of_date).await?
            }
        } else {
            resolve_saved_portfolio_as_weights(state, id, body.as_of_date).await?
        }
    } else {
        resolve_portfolio(
            body.portfolio_key.as_deref(),
            body.portfolio_name.as_deref(),
            body.portfolio_holdings.as_ref(),
            mode,
        )?
    };
    let real_portfolio_name = portfolio.name.clone();
    if effective_privacy_mode(state, mode, body.privacy_mode) {
        portfolio.name = "Private Portfolio".to_string();
        portfolio.description = "Anonymized portfolio weights".to_string();
    }
    let effective_benchmark = body
        .benchmark
        .clone()
        .or_else(|| portfolio.benchmark.clone());

    let horizons: Vec<(String, f64)> = if body.horizons.is_empty() {
        default_tactical_horizons()
    } else {
        body.horizons
            .iter()
            .map(|h| (h.label.trim().to_string(), h.horizon_weeks))
            .collect()
    };

    let sample_tag = body
        .sample_scenario_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let req = RunHorizonScenarioRequest {
        scenario_text,
        horizons,
        weight_mode: body.weight_mode,
        portfolio,
        portfolio_key,
        market_date: body.as_of_date,
        benchmark: effective_benchmark,
        language: body.language,
        skip_cache: false,
    };
    Ok(ResolvedHorizonRun {
        req,
        sample_tag,
        mtm_nav: if mode == "visitor" { None } else { mtm_nav },
        mtm_currency: if mode == "visitor" {
            None
        } else {
            mtm_currency
        },
        real_portfolio_name,
    })
}

/// `POST /api/scenarios/horizon-path` — one-shot LLM Macro-First Multi-Horizon scenario run.
pub async fn horizon_path_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<HorizonScenarioRunRequest>,
) -> Result<Json<HorizonPathResponse>, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let resolved = resolve_horizon_run_inputs(&state, &headers, &ctx, &body).await?;
    ctx.tag_run_dimensions(
        Some(resolved.sample_tag.as_deref().unwrap_or("horizon_custom")),
        Some(resolved.req.portfolio_key.as_str()),
    );
    let (model, _telemetry) = state.metered_gemini().await?;
    let progress = CacheHitContextSink { ctx };

    let mut resp = run_horizon_scenario(&state.deps, &model, &resolved.req, &progress)
        .await
        .map_err(map_run_error)?;
    resp.portfolio_name = resolved.real_portfolio_name;
    if let Some(nav) = resolved.mtm_nav.filter(|v| v.is_finite() && *v > 0.0) {
        resp.portfolio_nav = Some(nav);
        resp.reporting_currency = resolved.mtm_currency.or_else(|| Some("USD".to_string()));
    }
    Ok(Json(resp))
}

/// `POST /api/scenarios/horizon-path-stream` — SSE streaming Macro-First Multi-Horizon scenario run.
pub async fn horizon_path_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<HorizonScenarioRunRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_llm_limit(&ctx)?;
    let resolved = resolve_horizon_run_inputs(&state, &headers, &ctx, &body).await?;
    ctx.tag_run_dimensions(
        Some(resolved.sample_tag.as_deref().unwrap_or("horizon_custom")),
        Some(resolved.req.portfolio_key.as_str()),
    );
    let (model, _telemetry) = state.metered_gemini().await?;

    let (tx, rx) = sse_channel();
    let deps = state.deps.clone();
    let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
    tokio::spawn(async move {
        match run_horizon_scenario(&deps, &model, &resolved.req, &sink).await {
            Ok(mut resp) => {
                resp.portfolio_name = resolved.real_portfolio_name;
                if let Some(nav) = resolved.mtm_nav.filter(|v| v.is_finite() && *v > 0.0) {
                    resp.portfolio_nav = Some(nav);
                    resp.reporting_currency =
                        resolved.mtm_currency.or_else(|| Some("USD".to_string()));
                }
                match serde_json::to_value(resp) {
                    Ok(result) => {
                        let _ = tx.send(SseEvent::Done { result }).await;
                    }
                    Err(err) => {
                        let _ = tx
                            .send(SseEvent::Error {
                                message: format!(
                                    "Failed to serialize horizon path response: {err}"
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
                        code: err.sse_error_code(),
                    })
                    .await;
            }
        }
    });

    Ok(sse_response_from_rx(rx))
}
