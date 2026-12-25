pub use nami_analysis::compare as analysis_compare;
pub use nami_analysis::matrix as analysis_matrix;
pub use nami_analysis::nl as analysis_nl;
pub use nami_analysis::sizing as analysis_sizing;

pub mod analysis_service;
pub mod context;
pub mod errors;
pub mod logging;
pub mod mcp;
pub mod mcp_analysis;
pub(crate) mod mcp_common;
pub mod mcp_gateway;
pub mod mcp_personal_wealth;
pub mod mcp_predictive_stress;
pub mod mcp_wealth;
pub mod metrics;
pub mod middleware;
pub mod monte_carlo_service;
pub mod oauth;
pub(crate) mod personal_wealth_import;
pub mod personal_wealth_service;
pub mod predictive_stress_service;
pub mod ratelimit;
pub mod routes;
pub mod security;
pub mod spa;
pub mod sse;
pub mod state;
pub mod wealth_service;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::Router;
use http::Method;
use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::traits::{
    AccessTokenProvider, CuratedFactorStore, GeminiTransport, JsonCache, MarketDataProvider,
    PersistenceStore,
};
use nami_data::{
    FieldCipher, FileBackedPersistenceStore, FirestoreRestStore, GcpAuthProvider,
    GcsCuratedFactorStore, GcsJsonCache, WarmCache, YahooMarketData, EVENT_MATRIX_CACHE_PREFIX,
    MARKET_CACHE_PREFIX,
};
use nami_llm::{
    AnalysisReviewCache, PredictiveRefreshSingleFlight, ScenarioEngineDeps, ScenarioSingleFlight,
    VertexGeminiTransport,
};

use crate::logging::emit_json_log;
use crate::middleware::{
    build_cors_layer, build_sse_aware_compression_layer, request_context_middleware,
};
use crate::ratelimit::InMemoryRateLimiter;
use crate::spa::{spa_router, SpaConfig};
use crate::state::{default_cloud_logging_fetcher, default_gcs_ping, AppState};

const REGIME_WARM_LOOKBACK_WEEKS: usize = 52;
const HTTP_CLIENT_TIMEOUT_SECS: u64 = 30;

/// Defense-in-depth CSRF check on cookie-authenticated state-changing `/api/*` routes.
async fn api_csrf_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    if matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        let expected_origin = oauth::public_origin(&state.config, req.headers());
        if let Err(msg) = security::verify_same_origin_csrf(
            req.headers(),
            &expected_origin,
            &state.config.cors_allow_origins,
        ) {
            return crate::errors::ApiError::forbidden(msg).into_response();
        }
    }
    next.run(req).await
}

/// Default per-IP rate limiter for general `/api/*` traffic (honoring `RATE_LIMIT_DEFAULT`),
/// exempting lightweight health/readiness probes.
async fn api_default_rate_limit_middleware(
    State(limiter): State<Option<Arc<InMemoryRateLimiter>>>,
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    if let Some(ref lim) = limiter {
        let path = req.uri().path();
        if path != "/api/health" && path != "/api/ready" {
            let key = req
                .extensions()
                .get::<crate::context::RequestContext>()
                .map(|c| c.client_ip.as_str())
                .unwrap_or("unknown");
            if let Err(err) = lim.check(key) {
                return crate::errors::ApiError::rate_limited(err.to_string()).into_response();
            }
        }
    }
    next.run(req).await
}

/// Mount all `/api/*` routes, the built-in OAuth 2.1 authorization server,
/// the embedded Streamable HTTP MCP server (`/mcp`), the Vite SPA fallback,
/// SSE-aware gzip compression, structured request-context access logging, and optional CORS.
pub fn build_router(state: AppState) -> Router {
    let cors = build_cors_layer(&state.config.cors_allow_origins);
    let spa = spa_router(state.spa_config.clone());
    let default_limiter = InMemoryRateLimiter::from_spec_str(&state.config.rate_limit_default)
        .ok()
        .map(Arc::new);

    let api = routes::api_router(state.clone())
        .layer(from_fn_with_state(state.clone(), api_csrf_middleware))
        .layer(from_fn_with_state(
            default_limiter,
            api_default_rate_limit_middleware,
        ));

    let mut router = api
        .merge(oauth::router())
        .merge(mcp::router())
        .with_state(state)
        .merge(spa)
        .layer(build_sse_aware_compression_layer())
        .layer(from_fn(request_context_middleware));

    if let Some(cors_layer) = cors {
        router = router.layer(cors_layer);
    }

    router
}

/// Construct the production [`AppState`] wired to real GCP ADC, GCS caches,
/// Yahoo Finance v8 market data, Firestore REST v1 persistence, and Vertex AI Gemini.
pub fn build_production_state(config: Config) -> Result<AppState> {
    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_CLIENT_TIMEOUT_SECS))
        .build()
        .map_err(|err| NamiError::Config(format!("Failed to build HTTP client: {err}")))?;

    // Dedicated streaming client for Vertex AI: NO overall body `.timeout(...)`,
    // because `VertexGeminiTransport` enforces its own 120s per-chunk liveness guard
    // so long grounded thinking chains stay alive while bytes flow.
    let gemini_http_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| NamiError::Config(format!("Failed to build Gemini HTTP client: {err}")))?;

    let auth: Arc<dyn AccessTokenProvider> = Arc::new(GcpAuthProvider::from_config(&config)?);

    let scenario_gcs = Arc::new(GcsJsonCache::new(
        &config.gcs_bucket,
        "scenario_cache",
        Arc::clone(&auth),
    )?);
    let decomposition_gcs = Arc::new(GcsJsonCache::new(
        &config.gcs_bucket,
        "decomposition_cache",
        Arc::clone(&auth),
    )?);
    let market_gcs = Arc::new(GcsJsonCache::new(
        &config.gcs_bucket,
        MARKET_CACHE_PREFIX,
        Arc::clone(&auth),
    )?);
    let event_gcs = Arc::new(GcsJsonCache::new(
        &config.gcs_bucket,
        EVENT_MATRIX_CACHE_PREFIX,
        Arc::clone(&auth),
    )?);

    let gcs_bucket_ping = default_gcs_ping(Arc::clone(&scenario_gcs));

    let scenario_cache: Arc<dyn JsonCache> = scenario_gcs;
    let decomposition_cache: Arc<dyn JsonCache> = decomposition_gcs;
    let market_cache: Arc<dyn JsonCache> = market_gcs;
    let event_cache: Arc<dyn JsonCache> = event_gcs;

    let curated_store: Arc<dyn CuratedFactorStore> = Arc::new(GcsCuratedFactorStore::new(
        &config.gcs_bucket,
        Arc::clone(&auth),
    )?);

    let market: Arc<dyn MarketDataProvider> = Arc::new(YahooMarketData::with_ttl(
        Some(market_cache),
        config.market_data_cache_ttl_hours,
    )?);
    let warm_cache = Arc::new(WarmCache::with_stores(
        Some(event_cache),
        Some(curated_store),
    ));

    let field_cipher = match config
        .portfolio_encryption_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let mut cipher = FieldCipher::from_encoded_key(raw)?;
            if let Some(prev) = config
                .portfolio_encryption_key_previous
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cipher = cipher.with_previous_encoded_keys(prev)?;
            }
            Some(cipher)
        }
        None => None,
    };
    let store: Arc<dyn PersistenceStore> = match config
        .personal_wealth_local_store_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(local_path) => Arc::new(FileBackedPersistenceStore::open(local_path, field_cipher)?),
        None => Arc::new(
            FirestoreRestStore::new(&config.google_cloud_project, Arc::clone(&auth))?
                .with_field_cipher(field_cipher),
        ),
    };
    let gemini_transport: Arc<dyn GeminiTransport> = Arc::new(VertexGeminiTransport::new(
        &config,
        Arc::clone(&auth),
        gemini_http_client,
    ));

    let deps = Arc::new(ScenarioEngineDeps {
        config: config.clone(),
        market,
        warm_cache,
        scenario_cache,
        decomposition_cache,
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    });

    let llm_limiter = Arc::new(InMemoryRateLimiter::from_spec_str(&config.rate_limit_llm)?);
    let unlock_limiter = Arc::new(InMemoryRateLimiter::from_spec_str(
        &config.rate_limit_unlock,
    )?);
    let interest_limiter = Arc::new(InMemoryRateLimiter::from_spec_str("30/minute")?);

    let metrics_fetcher = default_cloud_logging_fetcher(
        http_client.clone(),
        Arc::clone(&auth),
        config.google_cloud_project.clone(),
    );

    Ok(AppState {
        config,
        deps,
        store,
        gemini_transport,
        auth_provider: Some(auth),
        gcs_bucket_ping,
        http_client,
        llm_limiter,
        unlock_limiter,
        interest_limiter,
        passcode_override: None,
        spa_config: SpaConfig::detect(),
        docs_dir: None,
        metrics_fetcher,
        predictive_refresh_sf: Arc::new(PredictiveRefreshSingleFlight::new()),
        predictive_jobs: Arc::new(Mutex::new(HashMap::new())),
        analysis_review_cache: Arc::new(AnalysisReviewCache::new()),
        analysis_run_reviews: Arc::new(Mutex::new(HashMap::new())),
    })
}

/// Fail-open background startup warm populating in-process factor, event-matrix,
/// regime-indicator, and display-FX caches off the request path.
pub async fn background_warm(deps: Arc<ScenarioEngineDeps>) {
    let lookback = deps.config.beta_lookback_weeks;
    let market = deps.market.as_ref();
    let warm_cache = deps.warm_cache.as_ref();

    let ((), event_res, regime_opt, fx_res, _fred_opt, _jgb_opt) = tokio::join!(
        warm_cache.warm(lookback, market),
        warm_cache.get_event_returns_matrix(market),
        warm_cache.get_regime_indicators(REGIME_WARM_LOOKBACK_WEEKS, market),
        warm_cache.get_display_fx_rates(None, market),
        warm_cache.get_fred_macro_curves(),
        warm_cache.get_jgb_macro_curves(),
    );

    if let Err(err) = event_res {
        tracing::warn!("Background warm: event matrix unavailable ({err})");
    }
    if regime_opt.is_none() {
        tracing::warn!("Background warm: regime indicators unavailable");
    }
    if fx_res.rates.is_empty() {
        tracing::warn!("Background warm: display FX rates empty");
    }

    emit_json_log(
        "INFO",
        "nami.warm",
        "background startup warm complete",
        None,
    );
}
