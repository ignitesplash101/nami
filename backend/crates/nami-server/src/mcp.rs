//! Embedded Streamable HTTP Model Context Protocol (MCP) server mounted at `/mcp`.
//!
//! Speaks JSON-RPC 2.0 over Streamable HTTP (protocol revisions `2025-06-18` and
//! `2025-03-26`), protected by the built-in OAuth 2.1 + PKCE authorization server
//! (`oauth.rs`) or an optional static `MCP_API_KEY` Bearer credential.
//!
//! Exposes admin portfolio CRUD & snapshots, zero-LLM analytics (factor profile,
//! 9-scenario stress pack, 31-event historical replay, shock completion, multi-horizon
//! trajectory), metered LLM stress scenarios & adjustments, saved scenario history,
//! generic `search`/`fetch` connectors, MCP resources, and workflow prompts.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Extension, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use chrono::NaiveDate;
use futures_util::stream;
use http::header::{
    ACCEPT, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ALLOW, CACHE_CONTROL, CONTENT_TYPE,
    ORIGIN, VARY,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use indexmap::IndexMap;
use nami_core::calendar::{latest_market_date, validate_market_date};
use nami_core::config::{Config, McpToolMode};
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::{
    sample_portfolios, validate_holdings, validate_nav, validate_quantities, Portfolio,
};
use nami_core::samples::{sample_scenario_by_key, scenario_fallback_events, SAMPLE_SCENARIOS};
use nami_core::schemas::{
    HorizonCheckpointInput, HorizonPathResponse, HorizonWeightMode, OptimizationBookMode,
    OptimizationGoal, OptimizerBound, OptimizerView, PortfolioHoldingsMode,
    PortfolioOptimizeResponse, PortfolioSnapshotRecord, PortfolioSnapshotRequest,
    SavePortfolioRequest, SavedPortfolioRecord, ScenarioResult, ScenarioRunResponse,
    SupportedLanguage, UpdatePortfolioRequest,
};
use nami_core::traits::NoopProgress;
use nami_core::universe::factor_metadata;
use nami_core::wealth::PositionRecord;
use nami_core::NAMI_ENGINE_VERSION;
use nami_data::mark_book;
use nami_llm::{
    adjust_scenario_shocks, compute_book_profile_as_of, compute_events_replay_as_of,
    compute_horizon_path_free, compute_scenario_cache_key, compute_shock_completion,
    compute_stress_pack_as_of, default_tactical_horizons, optimize_portfolio, run_horizon_scenario,
    run_scenario, AdjustScenarioRequest, OptimizePortfolioEngineRequest, RunHorizonScenarioRequest,
    RunScenarioRequest,
};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, Semaphore};
use uuid::Uuid;

use crate::context::RequestContext;
use crate::errors::{
    map_adjust_error, map_free_engine_error, map_run_error, map_store_error, ApiError,
};
use crate::oauth::{self, McpCaller};
use crate::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use crate::routes::saved::{
    create_validated_portfolio, create_validated_snapshot, update_validated_portfolio,
};
use crate::routes::scenarios::{
    build_reproducibility, MAX_SCENARIO_TEXT_CHARS, MIN_SCENARIO_TEXT_CHARS,
};
use crate::routes::{
    cached_analog_events, extract_context, resolve_saved_portfolio, SAVED_PORTFOLIO_KEY_PREFIX,
};
use crate::state::AppState;

pub const MCP_PROTOCOL_LATEST: &str = "2025-06-18";
pub const MCP_PROTOCOL_COMPAT: &str = "2025-03-26";

const MAX_MCP_BODY_BYTES: usize = 1_048_576; // 1 MiB
const MAX_MCP_BATCH_LEN: usize = 16;
const SSE_HEARTBEAT_SECS: u64 = 5;
const GET_SSE_KEEPALIVE_SECS: u64 = 15;
const GET_SSE_MAX_TICKS: usize = 4; // 60s finite lifetime so idle GET /mcp reconnects don't pile up
const MAX_CONCURRENT_MCP_GET_SSE: usize = 16;

fn mcp_get_sse_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_MCP_GET_SSE)))
}

fn mcp_post_limiter() -> &'static InMemoryRateLimiter {
    static LIM: OnceLock<InMemoryRateLimiter> = OnceLock::new();
    LIM.get_or_init(|| {
        InMemoryRateLimiter::new(RateLimitSpec {
            max_requests: 60,
            window_secs: 60,
        })
    })
}

struct AbortOnDropHandle(tokio::task::AbortHandle);
impl Drop for AbortOnDropHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

const MCP_SESSION_HEADER: HeaderName = HeaderName::from_static("mcp-session-id");
const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const MCP_RESOURCE_NOT_FOUND: i64 = -32002;

const LONG_RUNNING_TOOLS: &[&str] = &[
    "run_stress_scenario",
    "adjust_scenario_shocks",
    "run_horizon_scenario",
    "run_stress_pack",
    "profile_portfolio",
    "replay_historical_events",
    "complete_factor_shocks",
    "compute_horizon_path",
    "optimize_portfolio",
    "run_monte_carlo",
    "get_mtm_valuation",
    "get_risk_analytics",
    "run_reverse_stress_test",
    "simulate_what_if",
    "generate_portfolio_report",
    "run_predictive_stress_baseline",
    "refresh_predictive_stress_scenarios",
    "replay_predictive_stress",
];

const MCP_MODE_HEADER: HeaderName = HeaderName::from_static("x-nami-mcp-mode");

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/mcp",
            post(mcp_post)
                .get(mcp_get)
                .delete(mcp_delete)
                .options(mcp_options)
                .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES)),
        )
        .route(
            "/mcp/compact",
            post(mcp_post_compact)
                .get(mcp_get)
                .delete(mcp_delete)
                .options(mcp_options)
                .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES)),
        )
        .route(
            "/mcp/full",
            post(mcp_post_full)
                .get(mcp_get)
                .delete(mcp_delete)
                .options(mcp_options)
                .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES)),
        )
}

fn is_loopback_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host_no_port = if let Some(v6) = host.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(host_no_port, "localhost" | "127.0.0.1" | "::1")
}

/// MCP Streamable HTTP DNS-rebinding defense: non-browser MCP clients omit `Origin` and
/// are allowed; browser requests carrying an `Origin` must match `public_origin`, an
/// explicitly configured `CORS_ALLOW_ORIGINS` entry, or loopback in non-prod environments.
fn validate_mcp_origin(config: &Config, headers: &HeaderMap) -> Result<Option<String>, Response> {
    let Some(raw) = headers.get(ORIGIN) else {
        return Ok(None);
    };
    let Ok(origin_str) = raw.to_str() else {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "invalid_origin", "detail": "Invalid Origin header." })),
        )
            .into_response());
    };
    let origin = origin_str.trim().trim_end_matches('/');
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "invalid_origin", "detail": "Rejected null/empty Origin header." })),
        )
            .into_response());
    }

    let expected = oauth::public_origin(config, headers);
    let matches_self = origin.eq_ignore_ascii_case(expected.trim_end_matches('/'));
    let matches_cors = config.cors_allow_origins.iter().any(|o| {
        let trimmed = o.trim().trim_end_matches('/');
        !trimmed.is_empty() && trimmed != "*" && trimmed.eq_ignore_ascii_case(origin)
    });
    let matches_dev_loopback =
        !config.environment.eq_ignore_ascii_case("prod") && is_loopback_origin(origin);

    if matches_self || matches_cors || matches_dev_loopback {
        Ok(Some(origin.to_string()))
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden_origin",
                "detail": "Origin is not allowed to access /mcp."
            })),
        )
            .into_response())
    }
}

fn sanitize_session_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(&MCP_SESSION_HEADER)?.to_str().ok()?.trim();
    if raw.is_empty() || raw.len() > 128 {
        return None;
    }
    if raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Some(raw.to_string())
    } else {
        None
    }
}

fn apply_mcp_headers(
    headers: &mut HeaderMap,
    session_id: Option<&str>,
    validated_origin: Option<&str>,
) {
    if let Some(orig) = validated_origin {
        if let Ok(val) = HeaderValue::from_str(orig) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
            headers.insert(VARY, HeaderValue::from_static("Origin"));
        }
    }
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, Accept, Mcp-Session-Id, Mcp-Protocol-Version, Last-Event-ID, X-Nami-Mcp-Mode",
        ),
    );
    headers.insert(
        ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Mcp-Session-Id, WWW-Authenticate"),
    );
    if let Some(sid) = session_id {
        if let Ok(val) = HeaderValue::from_str(sid) {
            headers.insert(MCP_SESSION_HEADER, val);
        }
    }
}

async fn mcp_options(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let validated_origin = match validate_mcp_origin(&state.config, &headers) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let mut resp = StatusCode::NO_CONTENT.into_response();
    apply_mcp_headers(resp.headers_mut(), None, validated_origin.as_deref());
    resp
}

async fn mcp_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Response {
    let validated_origin = match validate_mcp_origin(&state.config, &headers) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let ctx = extract_context(ext);
    if let Err(unauth) = oauth::authorize_mcp_request(&state, &headers, Some(&ctx)).await {
        return unauth;
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    apply_mcp_headers(resp.headers_mut(), None, validated_origin.as_deref());
    resp
}

async fn mcp_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Response {
    let validated_origin = match validate_mcp_origin(&state.config, &headers) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let ctx = extract_context(ext);
    if let Err(unauth) = oauth::authorize_mcp_request(&state, &headers, Some(&ctx)).await {
        return unauth;
    }

    let accepts_sse = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
    if !accepts_sse {
        let mut resp = (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({
                "detail": "Send POST /mcp with JSON-RPC 2.0 or GET /mcp with Accept: text/event-stream."
            })),
        )
            .into_response();
        resp.headers_mut().insert(
            ALLOW,
            HeaderValue::from_static("POST, GET, DELETE, OPTIONS"),
        );
        apply_mcp_headers(resp.headers_mut(), None, validated_origin.as_deref());
        return resp;
    }

    let Ok(permit) = Arc::clone(mcp_get_sse_semaphore()).try_acquire_owned() else {
        let mut resp = (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "detail": "Too many concurrent GET /mcp SSE streams; retry shortly."
            })),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            HeaderValue::from_static("5"),
        );
        apply_mcp_headers(resp.headers_mut(), None, validated_origin.as_deref());
        return resp;
    };

    let session_id = sanitize_session_id(&headers);

    let keepalive_stream = stream::unfold((0usize, permit), |(tick, permit)| async move {
        if tick == 0 {
            return Some((
                Ok::<Bytes, Infallible>(Bytes::from_static(b": connected\n\n")),
                (1, permit),
            ));
        }
        if tick > GET_SSE_MAX_TICKS {
            drop(permit);
            return None;
        }
        tokio::time::sleep(Duration::from_secs(GET_SSE_KEEPALIVE_SECS)).await;
        Some((
            Ok(Bytes::from_static(b": keepalive\n\n")),
            (tick + 1, permit),
        ))
    });

    let mut resp = Response::new(Body::from_stream(keepalive_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut()
        .insert(X_ACCEL_BUFFERING, HeaderValue::from_static("no"));
    apply_mcp_headers(
        resp.headers_mut(),
        session_id.as_deref(),
        validated_origin.as_deref(),
    );
    resp
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

fn json_http_response(
    status: StatusCode,
    payload: Value,
    session_id: Option<&str>,
    validated_origin: Option<&str>,
) -> Response {
    let mut resp = (status, Json(payload)).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_mcp_headers(resp.headers_mut(), session_id, validated_origin);
    resp
}

fn request_wants_sse(headers: &HeaderMap, messages: &[Value]) -> bool {
    let accepts_sse = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
    if !accepts_sse {
        return false;
    }
    messages.iter().any(|msg| {
        if msg.get("method").and_then(Value::as_str) != Some("tools/call") {
            return false;
        }
        let Some(params) = msg.get("params") else {
            return false;
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return false;
        };
        if name == crate::mcp_gateway::GATEWAY_EXECUTE_TOOL {
            return params.get("arguments").is_some_and(|args| {
                if args.get("dry_run").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                crate::mcp_gateway::execute_args_need_sse(args, LONG_RUNNING_TOOLS)
                    || crate::mcp_gateway::execute_args_need_sse(
                        args,
                        crate::mcp_personal_wealth::PERSONAL_WEALTH_LONG_TOOLS,
                    )
            });
        }
        LONG_RUNNING_TOOLS.contains(&name)
            || crate::mcp_personal_wealth::PERSONAL_WEALTH_LONG_TOOLS.contains(&name)
    })
}

fn resolve_effective_mcp_mode(
    config: &Config,
    explicit_override: Option<McpToolMode>,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> McpToolMode {
    if let Some(m) = explicit_override {
        return m;
    }
    if let Some(raw) = query.get("mode") {
        if let Ok(m) = McpToolMode::parse(raw) {
            return m;
        }
    }
    if let Some(raw) = headers.get(&MCP_MODE_HEADER).and_then(|v| v.to_str().ok()) {
        if let Ok(m) = McpToolMode::parse(raw) {
            return m;
        }
    }
    config.mcp_tool_mode
}

async fn mcp_post(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let mode = resolve_effective_mcp_mode(&state.config, None, &query, &headers);
    mcp_post_with_mode(state, headers, ext, body, mode).await
}

async fn mcp_post_compact(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let mode =
        resolve_effective_mcp_mode(&state.config, Some(McpToolMode::Compact), &query, &headers);
    mcp_post_with_mode(state, headers, ext, body, mode).await
}

async fn mcp_post_full(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let mode = resolve_effective_mcp_mode(&state.config, Some(McpToolMode::Full), &query, &headers);
    mcp_post_with_mode(state, headers, ext, body, mode).await
}

async fn mcp_post_with_mode(
    state: AppState,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
    effective_mode: McpToolMode,
) -> Response {
    let validated_origin = match validate_mcp_origin(&state.config, &headers) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let ctx = extract_context(ext);
    let caller = match oauth::authorize_mcp_request(&state, &headers, Some(&ctx)).await {
        Ok(c) => c,
        Err(unauth) => return unauth,
    };

    if !state.llm_limiter.disabled && mcp_post_limiter().check(&ctx.client_ip).is_err() {
        return json_http_response(
            StatusCode::TOO_MANY_REQUESTS,
            jsonrpc_err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "MCP rate limit exceeded; slow down and retry shortly.",
            ),
            None,
            validated_origin.as_deref(),
        );
    }

    if body.len() > MAX_MCP_BODY_BYTES {
        return json_http_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            jsonrpc_err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Request body exceeds 1 MiB limit.",
            ),
            None,
            validated_origin.as_deref(),
        );
    }

    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                jsonrpc_err(
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("Malformed JSON payload: {err}"),
                ),
                None,
                validated_origin.as_deref(),
            );
        }
    };

    let (messages, is_batch) = match parsed {
        Value::Object(_) => (vec![parsed], false),
        Value::Array(arr) => {
            if arr.is_empty() {
                return json_http_response(
                    StatusCode::BAD_REQUEST,
                    jsonrpc_err(
                        Value::Null,
                        JSONRPC_INVALID_REQUEST,
                        "Empty JSON-RPC batch.",
                    ),
                    None,
                    validated_origin.as_deref(),
                );
            }
            if arr.len() > MAX_MCP_BATCH_LEN {
                return json_http_response(
                    StatusCode::BAD_REQUEST,
                    jsonrpc_err(
                        Value::Null,
                        JSONRPC_INVALID_REQUEST,
                        format!(
                            "JSON-RPC batch size ({}) exceeds maximum of {MAX_MCP_BATCH_LEN}.",
                            arr.len()
                        ),
                    ),
                    None,
                    validated_origin.as_deref(),
                );
            }
            (arr, true)
        }
        _ => {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                jsonrpc_err(
                    Value::Null,
                    JSONRPC_INVALID_REQUEST,
                    "JSON-RPC body must be an object or non-empty array.",
                ),
                None,
                validated_origin.as_deref(),
            );
        }
    };

    let incoming_session = sanitize_session_id(&headers);

    let has_initialize = messages
        .iter()
        .any(|m| m.get("method").and_then(Value::as_str) == Some("initialize"));
    let session_id = if has_initialize {
        Some(incoming_session.unwrap_or_else(|| Uuid::new_v4().to_string()))
    } else {
        incoming_session
    };

    let origin = oauth::public_origin(&state.config, &headers);

    // Notifications-only payloads require HTTP 202 Accepted with no body per Streamable HTTP spec.
    let all_notifications = messages.iter().all(|m| {
        m.is_object() && m.get("id").is_none() && m.get("method").and_then(Value::as_str).is_some()
    });
    if all_notifications {
        let mut resp = StatusCode::ACCEPTED.into_response();
        apply_mcp_headers(
            resp.headers_mut(),
            session_id.as_deref(),
            validated_origin.as_deref(),
        );
        return resp;
    }

    if request_wants_sse(&headers, &messages) {
        let (tx, rx) = mpsc::channel::<String>(4);
        let state_bg = state.clone();
        let ctx_bg = ctx.clone();
        let caller_bg = caller.clone();
        let origin_bg = origin.clone();
        let worker_handle = tokio::spawn(async move {
            let responses = execute_messages(
                &state_bg,
                &ctx_bg,
                &caller_bg,
                &origin_bg,
                effective_mode,
                messages,
            )
            .await;
            if let Some(payload) = collapse_responses(responses, is_batch) {
                if let Ok(serialized) = serde_json::to_string(&payload) {
                    let _ = tx.send(serialized).await;
                }
            }
        });
        let abort_guard = AbortOnDropHandle(worker_handle.abort_handle());

        let heartbeat = Duration::from_secs(SSE_HEARTBEAT_SECS);
        let sse_stream = stream::unfold(
            (false, false, rx, heartbeat, abort_guard),
            |(preamble_sent, finished, mut rx, heartbeat, abort_guard)| async move {
                if finished {
                    return None;
                }
                if !preamble_sent {
                    return Some((
                        Ok::<Bytes, Infallible>(Bytes::from_static(b": connected\n\n")),
                        (true, false, rx, heartbeat, abort_guard),
                    ));
                }
                match tokio::time::timeout(heartbeat, rx.recv()).await {
                    Ok(Some(json_line)) => Some((
                        Ok(Bytes::from(format!(
                            "event: message\ndata: {json_line}\n\n"
                        ))),
                        (true, true, rx, heartbeat, abort_guard),
                    )),
                    Ok(None) => None,
                    Err(_) => Some((
                        Ok(Bytes::from_static(b": keepalive\n\n")),
                        (true, false, rx, heartbeat, abort_guard),
                    )),
                }
            },
        );

        let mut resp = Response::new(Body::from_stream(sse_stream));
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        resp.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        resp.headers_mut()
            .insert(X_ACCEL_BUFFERING, HeaderValue::from_static("no"));
        apply_mcp_headers(
            resp.headers_mut(),
            session_id.as_deref(),
            validated_origin.as_deref(),
        );
        return resp;
    }

    let responses =
        execute_messages(&state, &ctx, &caller, &origin, effective_mode, messages).await;
    match collapse_responses(responses, is_batch) {
        Some(payload) => json_http_response(
            StatusCode::OK,
            payload,
            session_id.as_deref(),
            validated_origin.as_deref(),
        ),
        None => {
            let mut resp = StatusCode::ACCEPTED.into_response();
            apply_mcp_headers(
                resp.headers_mut(),
                session_id.as_deref(),
                validated_origin.as_deref(),
            );
            resp
        }
    }
}

fn collapse_responses(mut responses: Vec<Value>, is_batch: bool) -> Option<Value> {
    if responses.is_empty() {
        return None;
    }
    if is_batch {
        Some(Value::Array(responses))
    } else {
        Some(responses.remove(0))
    }
}

async fn execute_messages(
    state: &AppState,
    ctx: &RequestContext,
    caller: &McpCaller,
    origin: &str,
    effective_mode: McpToolMode,
    messages: Vec<Value>,
) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    for msg in messages {
        if let Some(resp) = dispatch_jsonrpc(state, ctx, caller, origin, effective_mode, msg).await
        {
            out.push(resp);
        }
    }
    out
}

async fn dispatch_jsonrpc(
    state: &AppState,
    ctx: &RequestContext,
    caller: &McpCaller,
    origin: &str,
    effective_mode: McpToolMode,
    msg: Value,
) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(jsonrpc_err(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Each JSON-RPC message must be a JSON object.",
        ));
    };

    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return id.map(|req_id| {
            jsonrpc_err(req_id, JSONRPC_INVALID_REQUEST, "Missing JSON-RPC method.")
        });
    };

    // Notifications carry no `id` and expect no JSON-RPC response object.
    let req_id = id?;

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match method {
        "initialize" => handle_initialize(&state.config, effective_mode, &params),
        "ping" => Ok(json!({})),
        "logging/setLevel" => Ok(json!({})),
        "tools/list" => Ok(handle_tools_list(&state.config, effective_mode, &params)),
        "tools/call" => handle_tools_call(state, ctx, caller, origin, &params).await,
        "resources/list" => Ok(json!({
            "resources": static_resource_definitions_for(
                state.config.personal_wealth_enabled,
                state.config.interactive_analysis_enabled,
                origin,
            )
        })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": resource_templates() })),
        "resources/read" => handle_resources_read(state, caller, origin, &params).await,
        "prompts/list" => Ok(json!({
            "prompts": prompt_definitions_for_flags(
                state.config.predictive_stress_enabled,
                state.config.personal_wealth_enabled,
            )
        })),
        "prompts/get" => handle_prompts_get_for_flags(
            state.config.predictive_stress_enabled,
            state.config.personal_wealth_enabled,
            &params,
        ),
        _ => Err((
            JSONRPC_METHOD_NOT_FOUND,
            format!("Unsupported MCP method: {method}"),
        )),
    };

    Some(match response {
        Ok(result) => jsonrpc_ok(req_id, result),
        Err((code, message)) => jsonrpc_err(req_id, code, message),
    })
}

fn canonicalize_json_for_hash(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = Map::with_capacity(map.len());
            for k in keys {
                sorted.insert(k.clone(), canonicalize_json_for_hash(&map[k]));
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json_for_hash).collect()),
        other => other.clone(),
    }
}

/// Stable deterministic SHA-256 fingerprint over the live advertised MCP `tools/list` schema catalog.
/// Changes whenever any tool name, description, annotation, inputSchema property, or enum changes.
pub fn compute_tools_schema_fingerprint(defs: &[Value]) -> String {
    use sha2::{Digest, Sha256};
    let canonical = Value::Array(defs.iter().map(canonicalize_json_for_hash).collect());
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(serialized.as_bytes()))
    )
}

fn handle_initialize(
    config: &nami_core::config::Config,
    effective_mode: McpToolMode,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(MCP_PROTOCOL_LATEST);
    let negotiated = if requested == MCP_PROTOCOL_COMPAT {
        MCP_PROTOCOL_COMPAT
    } else {
        MCP_PROTOCOL_LATEST
    };

    let catalog = crate::mcp_gateway::catalog(config);
    let total_tools = catalog.advertised(effective_mode).len();
    let catalog_ops = catalog.names.len();
    let full_schema_bytes = catalog.full_bytes;
    let advertised_schema_bytes = match effective_mode {
        McpToolMode::Compact => catalog.compact_bytes,
        McpToolMode::Full => full_schema_bytes,
    };
    let schema_token_savings_pct = if full_schema_bytes > 0
        && advertised_schema_bytes <= full_schema_bytes
    {
        ((1.0 - advertised_schema_bytes as f64 / full_schema_bytes as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let schema_fp = catalog.fingerprint(effective_mode);
    let catalog_ver = nami_core::analysis::ANALYSIS_CATALOG_VERSION;

    let instructions = if effective_mode == McpToolMode::Compact {
        format!(
            "Nami portfolio research. Search + Execute covers {catalog_ops} operations. \
             Use nami_search(query) for intent, names for schemas. If known, call nami_execute directly. \
             Use output.select or summary and return:false on intermediate steps. \
             Check scope and cost before changes or paid AI. \
             Always preserve nami's framing: {DISCLAIMER_SHORT}"
        )
    } else {
        format!(
            "nami is an admin-only multi-asset household wealth analytics, Monte Carlo simulation, \
             hypothetical stress explorer, interactive analysis, and factor-risk portfolio optimizer \
             exposing {total_tools} MCP tools ({catalog_ops} operations + Search/Execute gateway; \
             catalog {catalog_ver}, schema {schema_fp}). Capabilities include general-purpose \
             seeded Monte Carlo (`run_monte_carlo`), token-efficient pipelined execution (`nami_search`, \
             `nami_execute`), saved portfolios & multi-asset positions, static/nested/dynamic Boolean-tag \
             portfolio groups, multicurrency MTM valuation (USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF), \
             transaction-aware performance, Euler risk & reverse stress, 9-scenario stress pack, \
             31-event historical replay, Ledoit-Wolf shock completion, 1W-3Y macro trajectories, \
             validated executable-share optimization, What-If simulations, dry-run reconciliation, \
             interactive MCP Apps charts, and grounded LLM stress scenarios. Tip: connect to \
             `/mcp/compact` (or `?mode=compact`) for the 2-tool Search + Execute mode. \
             Always preserve nami's framing: {DISCLAIMER_SHORT}"
        )
    };

    Ok(json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": { "listChanged": false },
            "resources": { "subscribe": false, "listChanged": false },
            "prompts": { "listChanged": false },
        },
        "serverInfo": {
            "name": "nami",
            "title": "nami Portfolio Stress Explorer",
            "version": NAMI_ENGINE_VERSION,
        },
        "_meta": {
            "mcp_tool_mode": effective_mode.as_str(),
            "catalog_version": catalog_ver,
            "resource_version": nami_core::analysis::ANALYSIS_WIDGET_RESOURCE_VERSION,
            "schema_fingerprint": schema_fp,
            "advertised_tool_count": total_tools,
            "catalog_operation_count": catalog_ops,
            "advertised_schema_bytes": advertised_schema_bytes,
            "full_schema_bytes": full_schema_bytes,
            "schema_token_savings_pct": schema_token_savings_pct,
        },
        "instructions": instructions,
    }))
}

// ---------------------------------------------------------------------------
// MCP Tool Catalog (20 core + 14 wealth = 34 tools; +5 gated predictive = 39)
// ---------------------------------------------------------------------------

use crate::mcp_common::{tool_annotations, tool_err, tool_ok};

fn portfolio_selector_properties() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "portfolio_id".to_string(),
        json!({
            "type": "string",
            "description": "Saved admin portfolio ID (from list_portfolios). Takes priority over portfolio_key and portfolio_name."
        }),
    );
    m.insert(
        "group_id".to_string(),
        json!({
            "type": "string",
            "description": "Saved static or dynamic portfolio group ID (from manage_portfolio_groups). Resolved dynamically server-side without duplicating holdings."
        }),
    );
    m.insert(
        "dynamic_group_id".to_string(),
        json!({
            "type": "string",
            "description": "Alias for selecting a saved dynamic tag-rule portfolio group ID."
        }),
    );
    m.insert(
        "portfolio_ids".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Multiple saved portfolio IDs to aggregate dynamically."
        }),
    );
    m.insert(
        "tag_filter".to_string(),
        json!({
            "type": "object",
            "description": "Optional Boolean TagFilterExpr AST (and/or/not/has_tag/asset_class_in/currency_in/owner_in/tax_wrapper_in/liquidity_in/min_market_value/max_market_value/min_weight/max_weight)."
        }),
    );
    m.insert(
        "position_ids".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Optional subset of persistent position IDs to include."
        }),
    );
    m.insert(
        "snapshot_id".to_string(),
        json!({
            "type": "string",
            "description": "Optional historical portfolio snapshot ID to retrieve saved historical holdings."
        }),
    );
    m.insert(
        "include_proxies".to_string(),
        json!({
            "type": "boolean",
            "default": true,
            "description": "Whether to expand analytical risk proxies into factor/stress/optimizer risk models (default true; false counts proxied assets as unmodeled)."
        }),
    );
    m.insert(
        "privacy_mode".to_string(),
        json!({
            "type": "boolean",
            "default": false,
            "description": "When true, stored results leave out the portfolio's name. AI runs only ever send tickers and weights, never names or amounts."
        }),
    );
    m.insert(
        "reporting_currency".to_string(),
        json!({
            "type": "string",
            "enum": ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"],
            "description": "Reporting currency for MTM valuation and monetary outputs."
        }),
    );
    m.insert(
        "portfolio_name".to_string(),
        json!({
            "type": "string",
            "description": "Saved admin portfolio name (case-insensitive match) or sample book name when portfolio_id is omitted."
        }),
    );
    m.insert(
        "portfolio_key".to_string(),
        json!({
            "type": "string",
            "description": "Sample portfolio key ('msci_world', 'us_tech_growth', 'defensive_mix', 'japan_equity') or 'saved:<id>'."
        }),
    );
    m.insert(
        "portfolio_holdings".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "number" },
            "description": "Ad-hoc ticker-to-weight map (decimal weights such as 0.25 for 25%, or signed long/short weights). Used only if no saved portfolio is referenced."
        }),
    );
    m.insert(
        "position_quantities".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "number" },
            "description": "Ad-hoc ticker-to-share-count map (positive share counts, marked to market in USD)."
        }),
    );
    m
}

fn tool_definitions() -> Vec<Value> {
    let mut profile_props = portfolio_selector_properties();
    profile_props.insert(
        "as_of_date".to_string(),
        json!({
            "type": "string",
            "description": "Optional YYYY-MM-DD valuation date for mark-to-market shares portfolios (defaults to latest NYSE close)."
        }),
    );

    let mut stress_pack_props = portfolio_selector_properties();
    stress_pack_props.insert(
        "benchmark".to_string(),
        json!({
            "type": "string",
            "description": "Optional benchmark ticker override (e.g. 'SPY', 'ACWI', 'QQQ'). Defaults to the portfolio's configured benchmark."
        }),
    );

    let mut replay_props = portfolio_selector_properties();
    replay_props.insert(
        "tag".to_string(),
        json!({
            "type": "string",
            "description": "Optional historical event tag filter (e.g. 'inflation', 'banking', 'volatility', 'currency', 'pandemic')."
        }),
    );
    replay_props.insert(
        "limit".to_string(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": 50,
            "description": "Maximum number of events to return, sorted by worst portfolio P&L first (default 31)."
        }),
    );

    let mut complete_props = portfolio_selector_properties();
    complete_props.insert(
        "anchors".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "number" },
            "description": "Map of factor key to native-unit shock (equity/credit/commodity/FX decimal returns like -0.10 = -10%; rate yield changes like +0.01 = +100 bps; VIX log return)."
        }),
    );
    complete_props.insert(
        "horizon_weeks".to_string(),
        json!({
            "type": "number",
            "minimum": 0.2,
            "maximum": 156,
            "description": "Shock horizon in weeks (default 4.0)."
        }),
    );
    complete_props.insert(
        "as_of_date".to_string(),
        json!({
            "type": "string",
            "description": "Optional YYYY-MM-DD market as-of date."
        }),
    );

    let mut horizon_free_props = portfolio_selector_properties();
    horizon_free_props.insert(
        "checkpoints".to_string(),
        json!({
            "type": "array",
            "minItems": 1,
            "maxItems": 8,
            "description": "Ordered cumulative macro checkpoints from short to long horizon.",
            "items": {
                "type": "object",
                "required": ["label", "horizon_weeks", "macro_anchors"],
                "properties": {
                    "label": { "type": "string", "description": "Checkpoint label such as '1M', '3M', '1Y'." },
                    "horizon_weeks": { "type": "number", "description": "Cumulative horizon in weeks (1.0 to 156.0)." },
                    "macro_anchors": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Cumulative macro factor shocks at this checkpoint."
                    },
                    "overrides": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Optional explicit equity/sector/style factor overrides."
                    },
                    "periphery_shocks": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Optional holding-specific residual shocks."
                    },
                    "narrative_note": { "type": "string" }
                }
            }
        }),
    );
    horizon_free_props.insert(
        "weight_mode".to_string(),
        json!({
            "type": "string",
            "enum": ["buy_and_hold", "rebalanced"],
            "description": "Compounding convention across checkpoints (default 'buy_and_hold')."
        }),
    );
    horizon_free_props.insert("benchmark".to_string(), json!({ "type": "string" }));
    horizon_free_props.insert(
        "as_of_date".to_string(),
        json!({ "type": "string", "description": "Optional YYYY-MM-DD market as-of date." }),
    );
    horizon_free_props.insert("narrative".to_string(), json!({ "type": "string" }));

    let mut optimize_props = portfolio_selector_properties();
    optimize_props.insert(
        "goal".to_string(),
        json!({
            "type": "string",
            "enum": ["min_volatility", "risk_parity", "stress_hardened", "factor_target", "max_sharpe", "track_benchmark"],
            "default": "min_volatility",
            "description": "Optimization objective: 'min_volatility' (lowest total factor+specific vol), 'risk_parity' (Equal Risk Contribution across holdings), 'stress_hardened' (minimize worst-case / tail stress loss across Stress Pack & custom shocks), 'factor_target' (hit factor bounds/targets with minimum deviation from current book), 'max_sharpe' (Black-Litterman equilibrium + optional return views), or 'track_benchmark' (minimum active tracking error)."
        }),
    );
    optimize_props.insert(
        "book_mode".to_string(),
        json!({
            "type": "string",
            "enum": ["long_only", "funded_long_short", "dollar_neutral"],
            "default": "long_only",
            "description": "Position sign & leverage regime: 'long_only' (w >= 0, sum = 100%), 'funded_long_short' (net = 100%, e.g. 130/30), or 'dollar_neutral' (net = 0%)."
        }),
    );
    optimize_props.insert(
        "candidate_tickers".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Optional liquid hedge sleeves or new candidate tickers allowed to enter from 0% starting weight (e.g. ['CASH', 'SHY', 'TLT', 'GLD', 'USMV', 'XLP', 'XLE', 'UUP'])."
        }),
    );
    optimize_props.insert(
        "max_weight".to_string(),
        json!({
            "type": "number",
            "description": "Maximum single-position weight as a decimal (e.g. 0.25 = 25%)."
        }),
    );
    optimize_props.insert(
        "share_rounding_mode".to_string(),
        json!({
            "type": "string",
            "enum": ["integer", "exchange_lot", "fractional"],
            "default": "integer",
            "description": "Executable share rounding mode ('integer', 'exchange_lot' using 100-share lots on .T/.SI/.HK, or 'fractional')."
        }),
    );
    optimize_props.insert(
        "benchmark".to_string(),
        json!({
            "type": "string",
            "description": "Optional benchmark ticker (e.g. 'SPY', 'ACWI') for benchmark_tracking or active risk metrics."
        }),
    );
    optimize_props.insert(
        "household_constraints".to_string(),
        json!({
            "type": "object",
            "description": "Advanced household constraints (bounds accept either [min, max] tuples or {\"min\", \"max\"} objects).",
            "properties": {
                "tag_bounds": { "type": "object", "description": "Map of tag -> [min, max] or {min, max} decimal weight bounds." },
                "sector_bounds": { "type": "object", "description": "Map of sector -> [min, max] or {min, max} decimal weight bounds." },
                "asset_class_bounds": { "type": "object", "description": "Map of snake_case asset class (e.g. 'us_equity', 'jp_mutual_fund') -> [min, max] or {min, max}." },
                "currency_bounds": { "type": "object", "description": "Map of currency code (e.g. 'JPY', 'USD') -> [min, max] or {min, max}." },
                "preserve_wrappers": { "type": "array", "items": { "type": "string" }, "description": "Tax wrappers/tags to lock against sells (e.g. ['NISA', 'Retirement'])." },
                "optimize_only_tags": { "type": "array", "items": { "type": "string" }, "description": "Restrict active trades only to holdings carrying these tags." },
                "owner_isolation": { "type": "boolean", "default": false, "description": "Prevent cross-owner capital transfers." },
                "available_cash_only": { "type": "boolean", "default": false, "description": "Require per-account buys to be funded strictly from that account's cash + sell proceeds after costs." },
                "min_trade_amount_usd": { "type": "number", "description": "Minimum trade notional threshold in USD equivalent." },
                "share_rounding_mode": { "type": "string", "enum": ["integer", "exchange_lot", "fractional"] }
            }
        }),
    );
    optimize_props.insert(
        "min_weight".to_string(),
        json!({
            "type": "number",
            "description": "Minimum single-position weight as a decimal (>= 0 in long_only; negative allowed in long/short modes)."
        }),
    );
    optimize_props.insert(
        "max_gross_exposure".to_string(),
        json!({
            "type": "number",
            "description": "Maximum gross exposure sum(|w|) for funded_long_short (e.g. 1.6 = 130/30) or dollar_neutral (e.g. 2.0 = 100/100)."
        }),
    );
    optimize_props.insert(
        "max_turnover".to_string(),
        json!({
            "type": "number",
            "description": "Maximum one-way turnover 0.5 * sum(|w - w0|) as a decimal (e.g. 0.20 = 20% one-way rebalance budget)."
        }),
    );
    optimize_props.insert(
        "min_position_weight".to_string(),
        json!({
            "type": "number",
            "default": 0.005,
            "description": "Dust cleanup threshold for tiny positions (default 0.005 = 0.50%). Set 0 to disable."
        }),
    );
    optimize_props.insert(
        "transaction_cost_bps".to_string(),
        json!({
            "type": "number",
            "default": 10.0,
            "description": "Assumed one-way transaction cost in basis points (default 10 bps)."
        }),
    );
    optimize_props.insert(
        "risk_aversion".to_string(),
        json!({
            "type": "number",
            "description": "Optional risk aversion lambda for max_sharpe/mean-variance (omit to sweep for maximum Sharpe)."
        }),
    );
    optimize_props.insert(
        "factor_bounds".to_string(),
        json!({
            "type": "object",
            "additionalProperties": {
                "type": "object",
                "properties": {
                    "min": { "type": "number" },
                    "max": { "type": "number" },
                    "target": { "type": "number" }
                }
            },
            "description": "Absolute-unit factor exposure limits or targets keyed by factor ID (e.g. {\"SPY\": {\"max\": 0.75}, \"TNX\": {\"min\": -0.15, \"max\": 0.15}})."
        }),
    );
    optimize_props.insert(
        "ticker_bounds".to_string(),
        json!({
            "type": "object",
            "additionalProperties": {
                "type": "object",
                "properties": {
                    "min": { "type": "number" },
                    "max": { "type": "number" },
                    "target": { "type": "number" }
                }
            },
            "description": "Optional per-ticker weight min/max/target overrides (decimals)."
        }),
    );
    optimize_props.insert(
        "locked_tickers".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Tickers pinned to their exact current weight."
        }),
    );
    optimize_props.insert(
        "excluded_tickers".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Tickers forced to 0% weight (exclusions)."
        }),
    );
    optimize_props.insert(
        "max_stress_loss".to_string(),
        json!({
            "type": "number",
            "description": "Maximum tolerated loss (positive decimal, e.g. 0.12 keeps every stress scenario P&L >= -12%)."
        }),
    );
    optimize_props.insert(
        "stress_scenario_keys".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Optional subset of Stress Pack scenario keys to harden against (empty = all 9 scenarios)."
        }),
    );
    optimize_props.insert(
        "custom_stress_shocks".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "number" },
            "description": "Optional custom absolute-unit factor shock vector (e.g. {\"SPY\": -0.20, \"TNX\": 0.015}) included in Stress-Hardened optimization and comparison."
        }),
    );
    optimize_props.insert(
        "views".to_string(),
        json!({
            "type": "array",
            "description": "Optional Black-Litterman expected-return views for max_sharpe.",
            "items": {
                "type": "object",
                "required": ["ticker", "expected_return_annual"],
                "properties": {
                    "ticker": { "type": "string" },
                    "expected_return_annual": { "type": "number", "description": "Annualized expected return or relative spread (e.g. 0.15 = +15%/yr)." },
                    "confidence": { "type": "number", "default": 0.5, "description": "Conviction in (0.05, 0.99]." },
                    "vs_ticker": { "type": "string", "description": "Optional short leg for relative view (ticker outperforms vs_ticker)." }
                }
            }
        }),
    );
    optimize_props.insert(
        "portfolio_nav".to_string(),
        json!({
            "type": "number",
            "description": "Optional portfolio value in USD for trade notional sizing and dollar cost estimates (automatically inherited from saved portfolios when omitted)."
        }),
    );
    optimize_props.insert(
        "as_of_date".to_string(),
        json!({
            "type": "string",
            "description": "Optional YYYY-MM-DD market as-of date."
        }),
    );
    optimize_props.insert(
        "include_frontier".to_string(),
        json!({
            "type": "boolean",
            "default": true,
            "description": "Whether to return the 7-point Risk-vs-Turnover frontier curve (default true)."
        }),
    );
    optimize_props.insert(
        "save_as_portfolio_name".to_string(),
        json!({
            "type": "string",
            "description": "Optional: if provided, immediately saves the optimized weights as a new saved admin portfolio under this name."
        }),
    );

    let mut mc_props = portfolio_selector_properties();
    mc_props.insert("portfolio_nav".to_string(), json!({ "type": "number", "description": "Initial NAV in reporting currency (defaults to saved/MTM NAV or 100,000)." }));
    mc_props.insert("benchmark".to_string(), json!({ "type": "string" }));
    mc_props.insert(
        "as_of_date".to_string(),
        json!({ "type": "string", "description": "Optional YYYY-MM-DD market as-of date." }),
    );
    mc_props.insert("model".to_string(), json!({ "type": "string", "enum": ["student_t_factor", "gaussian_factor", "block_bootstrap", "regime_switching"], "default": "student_t_factor" }));
    mc_props.insert(
        "horizon_weeks".to_string(),
        json!({ "type": "integer", "minimum": 1, "maximum": 520, "default": 52 }),
    );
    mc_props.insert("horizon_days".to_string(), json!({ "type": "integer", "minimum": 1, "maximum": 3650, "description": "Convenience alias (e.g. 252 trading days -> 52 weeks)." }));
    mc_props.insert("horizon_years".to_string(), json!({ "type": "number", "minimum": 0.02, "maximum": 10.0, "description": "Convenience alias (e.g. 3.0 -> 156 weeks)." }));
    mc_props.insert(
        "step_weeks".to_string(),
        json!({ "type": "integer", "minimum": 1, "maximum": 13 }),
    );
    mc_props.insert(
        "num_paths".to_string(),
        json!({ "type": "integer", "minimum": 100, "maximum": 50000, "default": 10000 }),
    );
    mc_props.insert(
        "seed".to_string(),
        json!({ "type": "integer", "default": 42 }),
    );
    mc_props.insert(
        "degrees_of_freedom".to_string(),
        json!({ "type": "number", "minimum": 3.0, "maximum": 100.0, "default": 5.0 }),
    );
    mc_props.insert(
        "block_weeks".to_string(),
        json!({ "type": "integer", "minimum": 1, "maximum": 26, "default": 4 }),
    );
    mc_props.insert(
        "vol_multiplier".to_string(),
        json!({ "type": "number", "minimum": 0.0, "maximum": 4.0, "default": 1.0 }),
    );
    mc_props.insert("annual_drift_override".to_string(), json!({ "type": "number", "description": "Optional annualized portfolio drift override (e.g. 0.0 for pure risk view, 0.07 for +7%/yr)." }));
    mc_props.insert(
        "factor_drift_overrides".to_string(),
        json!({ "type": "object", "additionalProperties": { "type": "number" } }),
    );
    mc_props.insert("conditional_factor_shocks".to_string(), json!({ "type": "object", "additionalProperties": { "type": "number" }, "description": "Optional initial native-unit factor shocks completed via Ledoit-Wolf Schur complement before path evolution." }));
    mc_props.insert("rebalance_frequency".to_string(), json!({ "type": "string", "enum": ["buy_and_hold", "periodic", "threshold_band"], "default": "buy_and_hold" }));
    mc_props.insert(
        "rebalance_every_weeks".to_string(),
        json!({ "type": "integer", "minimum": 1, "maximum": 520, "default": 13 }),
    );
    mc_props.insert(
        "rebalance_band".to_string(),
        json!({ "type": "number", "default": 0.05 }),
    );
    mc_props.insert(
        "transaction_cost_bps".to_string(),
        json!({ "type": "number", "default": 5.0 }),
    );
    mc_props.insert(
        "antithetic".to_string(),
        json!({ "type": "boolean", "default": true }),
    );
    mc_props.insert("regime_params".to_string(), json!({ "type": "object", "description": "Markov 2-state stress regime params (p_calm_to_stress, p_stress_to_calm, stress_vol_multiplier, stress_corr_boost, stress_drift_annual, start_in_stress)." }));
    mc_props.insert("cashflow".to_string(), json!({ "type": "object", "description": "Recurring cashflow plan: { periodic_amount (+ deposit / - withdrawal), every_weeks, annual_inflation_rate }." }));
    mc_props.insert("target_returns".to_string(), json!({ "type": "array", "items": { "type": "number" }, "description": "Return targets evaluated at horizon and first-passage (e.g. [-0.20, 0.0, 0.15])." }));
    mc_props.insert("target_wealth_levels".to_string(), json!({ "type": "array", "items": { "type": "number" }, "description": "Reporting-currency wealth goals evaluated at horizon and first-passage." }));
    mc_props.insert("compare_portfolio_holdings".to_string(), json!({ "type": "object", "additionalProperties": { "type": "number" }, "description": "Optional second portfolio weights evaluated on identical CRN paths." }));
    mc_props.insert(
        "compare_portfolio_id".to_string(),
        json!({ "type": "string" }),
    );
    mc_props.insert(
        "compare_portfolio_key".to_string(),
        json!({ "type": "string" }),
    );
    mc_props.insert("compare_label".to_string(), json!({ "type": "string" }));
    mc_props.insert(
        "include_histogram".to_string(),
        json!({ "type": "boolean", "default": true }),
    );
    mc_props.insert(
        "include_fan_chart".to_string(),
        json!({ "type": "boolean", "default": true }),
    );

    let mut run_scenario_props = portfolio_selector_properties();
    run_scenario_props.insert(
        "scenario_text".to_string(),
        json!({
            "type": "string",
            "description": "Optional natural-language description of the hypothetical market stress (10-2000 characters). Omit both scenario_text and sample_scenario_key to let AI autonomously select today's single most likely near-term macro/market risk (default)."
        }),
    );
    run_scenario_props.insert(
        "sample_scenario_key".to_string(),
        json!({
            "type": "string",
            "description": "Optional curated sample scenario key (from list_factors_and_samples) when scenario_text is omitted."
        }),
    );
    run_scenario_props.insert(
        "execution_mode".to_string(),
        json!({
            "type": "string",
            "enum": ["metered_ai", "deterministic_preset"],
            "default": "metered_ai",
            "description": "Execution mode: 'metered_ai' (default, uses Gemini grounding) or 'deterministic_preset' ($0 fixed-shock replay for curated sample_scenario_key with zero AI calls)."
        }),
    );
    run_scenario_props.insert(
        "portfolio_nav".to_string(),
        json!({
            "type": "number",
            "description": "Optional portfolio NAV in USD for dollar P&L reporting on weight-based portfolios (overrides saved default_nav)."
        }),
    );
    run_scenario_props.insert(
        "benchmark".to_string(),
        json!({
            "type": "string",
            "description": "Optional benchmark ticker (e.g. 'SPY', 'ACWI') for active return computation."
        }),
    );
    run_scenario_props.insert(
        "as_of_date".to_string(),
        json!({
            "type": "string",
            "description": "Optional YYYY-MM-DD historical backdating date (defaults to latest NYSE close)."
        }),
    );
    run_scenario_props.insert(
        "language".to_string(),
        json!({
            "type": "string",
            "enum": ["en", "ja"],
            "description": "Output language for narrative and reasoning (default 'en')."
        }),
    );

    let mut horizon_llm_props = portfolio_selector_properties();
    horizon_llm_props.insert(
        "scenario_text".to_string(),
        json!({
            "type": "string",
            "description": "Optional natural-language multi-horizon macro thesis (10-2000 characters). Omit both scenario_text and sample_scenario_key to let AI autonomously select today's most likely multi-horizon cross-asset trajectory (default)."
        }),
    );
    horizon_llm_props.insert(
        "sample_scenario_key".to_string(),
        json!({ "type": "string" }),
    );
    horizon_llm_props.insert(
        "horizons".to_string(),
        json!({
            "type": "array",
            "description": "Optional custom horizon slots (defaults to tactical 1W/1M/3M/6M/1Y ladder).",
            "items": {
                "type": "object",
                "required": ["label", "horizon_weeks"],
                "properties": {
                    "label": { "type": "string" },
                    "horizon_weeks": { "type": "number" }
                }
            }
        }),
    );
    horizon_llm_props.insert(
        "weight_mode".to_string(),
        json!({
            "type": "string",
            "enum": ["buy_and_hold", "rebalanced"],
        }),
    );
    horizon_llm_props.insert("benchmark".to_string(), json!({ "type": "string" }));
    horizon_llm_props.insert(
        "as_of_date".to_string(),
        json!({ "type": "string", "description": "Optional YYYY-MM-DD market as-of date." }),
    );
    horizon_llm_props.insert(
        "language".to_string(),
        json!({ "type": "string", "enum": ["en", "ja"] }),
    );

    let tools = vec![
        json!({
            "name": "list_portfolios",
            "description": "List all saved admin portfolios (weights and mark-to-market shares) along with nami's curated sample portfolios.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_samples": {
                        "type": "boolean",
                        "description": "Whether to include curated sample portfolios alongside saved admin portfolios (default true)."
                    }
                }
            },
            "annotations": tool_annotations("List Portfolios", true, false, true, false),
        }),
        json!({
            "name": "get_portfolio",
            "description": "Fetch full holdings, share quantities, benchmark, default NAV, metadata, and dated historical snapshots for a saved admin portfolio or sample portfolio.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "portfolio_id": { "type": "string", "description": "Saved admin portfolio ID." },
                    "portfolio_name": { "type": "string", "description": "Saved or sample portfolio name (case-insensitive)." },
                    "portfolio_key": { "type": "string", "description": "Sample portfolio key or 'saved:<id>'." }
                }
            },
            "annotations": tool_annotations("Get Portfolio Details", true, false, true, false),
        }),
        json!({
            "name": "create_portfolio",
            "description": "Create and persist a new admin portfolio supporting either percentage weights (long-only or long/short) or share quantities (marked to market in the reporting currency).",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Portfolio display name (1-200 chars)." },
                    "description": { "type": "string", "description": "Optional portfolio description or mandate notes." },
                    "holdings_mode": {
                        "type": "string",
                        "enum": ["weights", "shares"],
                        "description": "Whether this portfolio stores target weights ('weights') or share counts ('shares', marked to market). Auto-inferred as 'shares' if position_quantities is given."
                    },
                    "holdings": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Ticker-to-weight map (decimal weights, e.g. 0.40 for 40%, or signed L/S weights)."
                    },
                    "position_quantities": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Ticker-to-share-count map for 'shares' (MTM) portfolios."
                    },
                    "positions": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "Detailed lots instead of a ticker map: ticker, quantity, and optional currency, account, avg_acquisition_price, manual_market_value, tags. IDs are assigned when omitted."
                    },
                    "benchmark": { "type": "string", "description": "Optional benchmark ticker (e.g. 'SPY', 'ACWI', 'QQQ')." },
                    "default_nav": { "type": "number", "description": "Optional default NAV in USD for weight-mode portfolios." },
                    "reporting_currency": { "type": "string", "description": "Optional reporting currency: USD, JPY, SGD, HKD, EUR, GBP, CAD, AUD or CHF." },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional categorization tags."
                    },
                    "is_default": { "type": "boolean", "description": "Mark this portfolio as the admin's default book." },
                    "owner_label": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Create Saved Portfolio", false, false, false, false),
        }),
        json!({
            "name": "update_portfolio",
            "description": "Update an existing saved admin portfolio's holdings, share quantities, metadata, benchmark, default NAV, tags, or default flag. Pass null for optional fields to clear them.",
            "inputSchema": {
                "type": "object",
                "required": ["portfolio_id"],
                "properties": {
                    "portfolio_id": { "type": "string", "description": "Saved portfolio ID to update." },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "holdings_mode": {
                        "type": "string",
                        "enum": ["weights", "shares"],
                        "description": "Auto-inferred as 'shares' if position_quantities is given. Switching to 'weights' needs holdings."
                    },
                    "holdings": {
                        "type": "object",
                        "additionalProperties": { "type": "number" }
                    },
                    "position_quantities": {
                        "type": ["object", "null"],
                        "additionalProperties": { "type": "number" }
                    },
                    "positions": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "Replaces every stored position. To change one, use manage_positions."
                    },
                    "benchmark": { "type": ["string", "null"] },
                    "default_nav": { "type": ["number", "null"] },
                    "reporting_currency": { "type": ["string", "null"] },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "is_default": { "type": "boolean" },
                    "owner_label": { "type": ["string", "null"] },
                    "save_snapshot": {
                        "type": "boolean",
                        "description": "When true and holdings are present, also records a dated holdings snapshot."
                    },
                    "snapshot_date": { "type": "string", "description": "YYYY-MM-DD date for the optional snapshot (defaults to latest NYSE close)." },
                    "snapshot_notes": { "type": "string", "description": "Notes for the optional snapshot." }
                }
            },
            "annotations": tool_annotations("Update Saved Portfolio", false, false, true, false),
        }),
        json!({
            "name": "delete_portfolio",
            "description": "Permanently delete a saved admin portfolio and all of its dated snapshots. Requires confirm=true.",
            "inputSchema": {
                "type": "object",
                "required": ["portfolio_id", "confirm"],
                "properties": {
                    "portfolio_id": { "type": "string", "description": "Saved portfolio ID to delete." },
                    "confirm": { "type": "boolean", "description": "Must be true to confirm irreversible deletion." }
                }
            },
            "annotations": tool_annotations("Delete Saved Portfolio", false, true, true, false),
        }),
        json!({
            "name": "save_portfolio_snapshot",
            "description": "Record a dated point-in-time holdings snapshot under an existing saved admin portfolio (for backdated stress testing and history tracking).",
            "inputSchema": {
                "type": "object",
                "required": ["portfolio_id"],
                "properties": {
                    "portfolio_id": { "type": "string" },
                    "as_of_date": { "type": "string", "description": "YYYY-MM-DD snapshot date (must be on or before latest NYSE close; defaults to latest NYSE close)." },
                    "holdings": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Optional weight holdings map for weight-only portfolios."
                    },
                    "position_quantities": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Actual share/unit quantities map for share-based portfolios."
                    },
                    "positions": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "Rich multi-asset positions with units, instrument_id, currency, cash, and manual values."
                    },
                    "reporting_currency": { "type": "string", "enum": ["USD","JPY","SGD","HKD","EUR","GBP","CAD","AUD","CHF"] },
                    "nav": { "type": "number" },
                    "gross_assets": { "type": "number" },
                    "total_liabilities": { "type": "number" },
                    "mark_prices": { "type": "object", "additionalProperties": { "type": "number" } },
                    "fx_rates": { "type": "object", "additionalProperties": { "type": "number" } },
                    "cash_flows": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "External cash flows (deposit, withdrawal, dividend, interest, fee, tax, transfer)."
                    },
                    "corporate_action_basis": { "type": "string", "enum": ["split_adjusted_current", "unadjusted_as_of_date", "unspecified"], "description": "How the units are counted. unadjusted_as_of_date: as held on that date, so later splits are applied when valuing." },
                    "snapshot_provenance": { "type": "string", "enum": ["recorded_point_in_time", "backfilled_from_current", "hypothetical_backcast"] },
                    "effective_pricing_date": { "type": "string" },
                    "effective_fx_date": { "type": "string" },
                    "replaces_same_date": { "type": "boolean", "description": "Needed when that date already has a snapshot with cash flows; ask the user if unclear. true: corrects it, so only this snapshot counts for that date. false: the cash flows of both count." },
                    "notes": { "type": "string" },
                    "owner_label": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Save Portfolio Snapshot", false, false, false, false),
        }),
        json!({
            "name": "profile_portfolio",
            "description": "Zero-LLM factor exposure profile: computes 28-factor ridge betas, per-name R-squared, and weekly idiosyncratic 1-sigma band for any saved, sample, or inline portfolio.",
            "inputSchema": {
                "type": "object",
                "properties": profile_props,
            },
            "annotations": tool_annotations("Profile Portfolio Factor Exposures", true, false, true, false),
        }),
        json!({
            "name": "run_stress_pack",
            "description": "Zero-LLM 9-scenario stress scorecard: evaluates a portfolio across nami's 9 curated macro regimes (AI capex unwind, sovereign yield spike, tariffs, energy shock, private credit, inflation hike, yen carry, banking stress, pandemic) with benchmark active returns.",
            "inputSchema": {
                "type": "object",
                "properties": stress_pack_props,
            },
            "annotations": tool_annotations("Run 9-Scenario Stress Pack", true, false, true, false),
        }),
        json!({
            "name": "replay_historical_events",
            "description": "Zero-LLM historical crisis replay: replays a portfolio's current factor exposures across nami's 31 curated historical stress episodes (2000-2025) using peak-to-trough factor moves.",
            "inputSchema": {
                "type": "object",
                "properties": replay_props,
            },
            "annotations": tool_annotations("Replay Historical Stress Events", true, false, true, false),
        }),
        json!({
            "name": "complete_factor_shocks",
            "description": "Zero-LLM Ledoit-Wolf covariance shock completion: given anchor shocks on one or more factors, infers conditional implied shocks across all 28 factors, Student-t5 plausibility band, tensioned shocks, and portfolio P&L impact.",
            "inputSchema": {
                "type": "object",
                "required": ["anchors"],
                "properties": complete_props,
            },
            "annotations": tool_annotations("Complete Factor Shocks", true, false, true, false),
        }),
        json!({
            "name": "compute_horizon_path",
            "description": "Zero-LLM multi-horizon macro trajectory (1W to 3Y): completes macro anchors at each checkpoint, compounds buy-and-hold or rebalanced P&L, computes drawdowns, rolling-window plausibility, and path-consistent factor attribution.",
            "inputSchema": {
                "type": "object",
                "required": ["checkpoints"],
                "properties": horizon_free_props,
            },
            "annotations": tool_annotations("Compute Multi-Horizon Trajectory", true, false, true, false),
        }),
        json!({
            "name": "optimize_portfolio",
            "description": "Zero-LLM institutional factor-risk & stress-aware portfolio optimizer: optimizes any saved, sample, or inline portfolio across 6 goal-first presets (min_volatility, risk_parity, stress_hardened, factor_target, max_sharpe with Black-Litterman views, track_benchmark), optional candidate hedge sleeves, turnover/position/factor/stress-loss guardrails, human-readable infeasibility diagnostics with closest-feasible fallback, before/after 9-scenario Stress Pack proof, 7-point Risk-vs-Turnover frontier, actionable trade sheet, and optional 1-step save as a new portfolio.",
            "inputSchema": {
                "type": "object",
                "properties": optimize_props,
            },
            "annotations": tool_annotations("Optimize Portfolio (Factor Risk & Stress)", false, false, false, false),
        }),
        json!({
            "name": "run_monte_carlo",
            "description": "Zero-LLM institutional Monte Carlo simulation engine (nami-mc-v2): simulates 100 to 50,000 reproducible paths over 1 week to 10 years across 4 models (student_t_factor, gaussian_factor, block_bootstrap, regime_switching) on any saved portfolio, group, tag slice, sample book, or custom weights. Supports antithetic variates, rebalancing (buy_and_hold/periodic/threshold_band with bps costs), recurring inflation-adjusted cashflows/withdrawals with depletion probability, optional initial conditional factor shocks, terminal & first-passage goal probabilities, fan-chart trajectories, Manistre-Hancock VaR/ES standard errors, worst-5% tail drivers, and Common-Random-Numbers (CRN) Before-vs-After portfolio comparison.",
            "inputSchema": {
                "type": "object",
                "properties": mc_props,
            },
            "annotations": tool_annotations("Run Portfolio Monte Carlo Simulation", true, false, true, false),
        }),
        json!({
            "name": "run_stress_scenario",
            "description": "Run a full grounded LLM hypothetical stress scenario on a portfolio: retrieves current macro context and historical analogs, derives 28-factor + periphery shocks, prices portfolio & benchmark P&L, computes Conditional Shapley attribution, severity ladder, and risk diagnostics, and returns a cache_key for follow-up shock adjustments.",
            "inputSchema": {
                "type": "object",
                "properties": run_scenario_props,
            },
            "annotations": tool_annotations("Run Grounded LLM Stress Scenario", true, false, false, true),
        }),
        json!({
            "name": "adjust_scenario_shocks",
            "description": "Modify factor shocks on an existing scenario run (via its cache_key) either with explicit numeric overrides or with a natural-language adjustment instruction, and reprice portfolio P&L and attribution.",
            "inputSchema": {
                "type": "object",
                "required": ["cache_key"],
                "properties": {
                    "cache_key": { "type": "string", "description": "cache_key returned by run_stress_scenario." },
                    "overrides": {
                        "type": "object",
                        "additionalProperties": { "type": "number" },
                        "description": "Partial or full factor-to-shock map (partial maps merge onto the cached scenario's remaining factors; mutually exclusive with adjustment_text)."
                    },
                    "adjustment_text": {
                        "type": "string",
                        "description": "Natural-language tweak to the scenario's shocks (mutually exclusive with overrides)."
                    },
                    "benchmark": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Adjust Scenario Shocks", true, false, false, true),
        }),
        json!({
            "name": "run_horizon_scenario",
            "description": "Run a full grounded LLM multi-horizon macro trajectory (1W to 3Y) for a natural-language macro thesis on a portfolio, producing checkpoint shocks, compounded drawdowns, holding trajectories, and rolling plausibility.",
            "inputSchema": {
                "type": "object",
                "properties": horizon_llm_props,
            },
            "annotations": tool_annotations("Run LLM Multi-Horizon Scenario", true, false, false, true),
        }),
        json!({
            "name": "list_factors_and_samples",
            "description": "List nami's 28-factor risk universe (keys, groups, native units, descriptions), 9 curated sample stress scenarios, and 31 historical analog events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group": {
                        "type": "string",
                        "description": "Optional factor group filter (e.g. 'market', 'style', 'sector', 'rates', 'credit', 'commodity', 'fx', 'volatility')."
                    }
                }
            },
            "annotations": tool_annotations("List Factors and Sample Scenarios", true, false, true, false),
        }),
        json!({
            "name": "list_saved_scenarios",
            "description": "List previously saved stress scenario runs stored in nami's admin library, with optional tag filter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tag": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            },
            "annotations": tool_annotations("List Saved Scenarios", true, false, true, false),
        }),
        json!({
            "name": "get_saved_scenario",
            "description": "Fetch the full persisted result, shocks, attribution, citations, and reproducibility metadata for a saved scenario ID.",
            "inputSchema": {
                "type": "object",
                "required": ["scenario_id"],
                "properties": {
                    "scenario_id": { "type": "string" }
                }
            },
            "annotations": tool_annotations("Get Saved Scenario", true, false, true, false),
        }),
        json!({
            "name": "search",
            "description": "Search across saved admin portfolios and groups, curated sample portfolios, saved scenarios, sample scenarios, and historical stress events. Returns canonical IDs compatible with `fetch`.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Search query keywords." }
                }
            },
            "annotations": tool_annotations("Search nami Library", true, false, true, false),
        }),
        json!({
            "name": "fetch",
            "description": "Fetch the full contents of a single nami document by its canonical ID returned from `search` (e.g. 'portfolio:<id>', 'group:<id>', 'sample_portfolio:<key>', 'saved_scenario:<id>', 'sample_scenario:<key>', 'event:<id>').",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Canonical document identifier from `search`." }
                }
            },
            "annotations": tool_annotations("Fetch nami Document", true, false, true, false),
        }),
    ];
    let mut all_tools = tools;
    all_tools.extend(crate::mcp_wealth::wealth_tool_definitions());
    all_tools
}

pub(crate) fn underlying_tool_definitions_for_flags(
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
    interactive_analysis_enabled: bool,
) -> Vec<Value> {
    let mut all_tools = tool_definitions();
    if interactive_analysis_enabled {
        // Attach MCP Apps chart widget metadata to `run_monte_carlo` when interactive analysis UI is active.
        for tool in &mut all_tools {
            if tool.get("name").and_then(Value::as_str) == Some("run_monte_carlo") {
                if let Some(obj) = tool.as_object_mut() {
                    obj.insert(
                        "_meta".to_string(),
                        crate::mcp_analysis::mcp_app_tool_meta(
                            "Running Monte Carlo simulation...",
                            "Monte Carlo distribution ready",
                        ),
                    );
                }
            }
        }
    }
    all_tools.extend(
        crate::mcp_predictive_stress::predictive_stress_tool_definitions(predictive_stress_enabled),
    );
    all_tools.extend(
        crate::mcp_personal_wealth::personal_wealth_tool_definitions(personal_wealth_enabled),
    );
    if interactive_analysis_enabled {
        all_tools.extend(crate::mcp_analysis::interactive_analysis_tool_definitions());
    }
    all_tools
}

pub(crate) fn tool_definitions_for_flags(
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
    interactive_analysis_enabled: bool,
) -> Vec<Value> {
    let mut all_tools = underlying_tool_definitions_for_flags(
        predictive_stress_enabled,
        personal_wealth_enabled,
        interactive_analysis_enabled,
    );
    all_tools.extend(crate::mcp_gateway::gateway_tool_definitions(
        interactive_analysis_enabled,
    ));
    all_tools
}

pub(crate) fn advertised_tool_definitions_for_mode(
    config: &nami_core::config::Config,
    mode: McpToolMode,
) -> &'static [Value] {
    crate::mcp_gateway::catalog(config).advertised(mode)
}

fn handle_tools_list(
    config: &nami_core::config::Config,
    effective_mode: McpToolMode,
    params: &Value,
) -> Value {
    let all_tools = advertised_tool_definitions_for_mode(config, effective_mode);
    let cursor = params.get("cursor").and_then(Value::as_str);
    let page_size = params.get("pageSize").and_then(Value::as_u64);
    if cursor.is_none() && page_size.is_none() {
        return json!({ "tools": all_tools });
    }
    let offset = cursor
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let limit = page_size.unwrap_or(25).clamp(1, 200) as usize;
    let total = all_tools.len();
    let end = (offset.saturating_add(limit)).min(total);
    let slice: Vec<Value> = if offset < total {
        all_tools[offset..end].to_vec()
    } else {
        Vec::new()
    };
    if end < total {
        json!({ "tools": slice, "nextCursor": end.to_string() })
    } else {
        json!({ "tools": slice })
    }
}

// ---------------------------------------------------------------------------
// Tool Execution Dispatch & Argument Helpers
// ---------------------------------------------------------------------------

struct ToolOutcome {
    text: String,
    structured: Value,
}

pub(crate) fn api_error_text(err: ApiError) -> String {
    if let Some(detail) = err.body.get("detail") {
        if let Some(s) = detail.as_str() {
            return s.to_string();
        }
        if let Some(arr) = detail.get("errors").and_then(Value::as_array) {
            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if !joined.is_empty() {
                return joined.join("; ");
            }
        }
        return detail.to_string();
    }
    format!("Request failed with status {}", err.status.as_u16())
}

/// Parse an optional structured argument; a malformed value is an error, not an omission.
fn opt_typed<T: serde::de::DeserializeOwned>(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<T>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|e| format!("Invalid '{key}': {e}")),
    }
}

fn opt_positions(args: &Map<String, Value>) -> Result<Option<Vec<PositionRecord>>, String> {
    let Some(rows) = opt_typed::<Vec<Map<String, Value>>>(args, "positions")? else {
        return Ok(None);
    };
    rows.into_iter()
        .enumerate()
        .map(|(at, row)| {
            crate::mcp_wealth::parse_position(row)
                .map_err(|e| format!("Invalid 'positions' (entry {at}): {e}"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

const SELECTOR_ARGUMENTS: &[&str] = &[
    "selector",
    "portfolio_id",
    "group_id",
    "portfolio_ids",
    "dynamic_group_id",
    "tag_filter",
    "position_ids",
    "snapshot_id",
    "portfolio_key",
    "portfolio_holdings",
    "portfolio_name",
    "reporting_currency",
    "as_of_date",
    "include_proxies",
    "privacy_mode",
];

/// Arguments the handlers read but the schemas leave out to stay small.
fn unlisted_arguments(tool: &str) -> &'static [&'static str] {
    match tool {
        "run_predictive_stress_baseline" | "replay_predictive_stress" => &["batch_size"],
        "simulate_wealth_paths" | "manage_wealth_plans" => &["as_of_date", "id"],
        "manage_wealth_accounts" | "manage_financial_goals" => &["id"],
        "manage_cashflows" => &["entry_id", "commitment_id", "reserve_id", "rule_id"],
        "create_financial_goal" => &[
            "recurring_cadence",
            "inflation_rate_override",
            "notes",
            "expected_revision",
        ],
        "create_portfolio" | "update_portfolio" => &[
            "portfolio_role",
            "account",
            "brokerage",
            "tax_wrapper",
            "archived",
        ],
        "get_portfolio"
        | "profile_portfolio"
        | "run_stress_pack"
        | "replay_historical_events"
        | "complete_factor_shocks"
        | "compute_horizon_path"
        | "optimize_portfolio"
        | "run_stress_scenario"
        | "run_horizon_scenario" => &["saved_portfolio_id", "benchmark", "as_of_date"],
        "analyze_by_tags"
        | "get_mtm_valuation"
        | "get_performance_analytics"
        | "get_risk_analytics"
        | "run_reverse_stress_test"
        | "simulate_what_if"
        | "generate_portfolio_report" => SELECTOR_ARGUMENTS,
        _ => &[],
    }
}

/// Reject misspelled arguments. Portfolio tools fall back to a default book when none
/// is named, so an ignored key would return plausible numbers for the wrong portfolio.
pub(crate) fn check_known_arguments(tool: &str, args: &Map<String, Value>) -> Result<(), String> {
    static ACCEPTED: OnceLock<HashMap<String, BTreeSet<String>>> = OnceLock::new();
    let accepted = ACCEPTED.get_or_init(|| {
        let names = |def: &Value| -> BTreeSet<String> {
            def["inputSchema"]["properties"]
                .as_object()
                .map(|p| p.keys().cloned().collect())
                .unwrap_or_default()
        };
        let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
        for def in tool_definitions() {
            let Some(name) = def["name"].as_str() else {
                continue;
            };
            let mut keys = names(&def);
            keys.extend(unlisted_arguments(name).iter().map(|k| k.to_string()));
            out.insert(name.to_string(), keys);
        }
        for def in crate::mcp_predictive_stress::predictive_stress_tool_definitions(true)
            .iter()
            .chain(&crate::mcp_personal_wealth::personal_wealth_tool_definitions(true))
        {
            if let Some(name) = def["name"].as_str() {
                let mut keys = names(def);
                keys.extend(unlisted_arguments(name).iter().map(|k| k.to_string()));
                out.insert(name.to_string(), keys);
            }
        }
        // The chart widget reuses one argument set across the analysis tools.
        let analysis = crate::mcp_analysis::interactive_analysis_tool_definitions();
        let shared: BTreeSet<String> = analysis.iter().flat_map(names).collect();
        for def in &analysis {
            if let Some(name) = def["name"].as_str() {
                out.insert(name.to_string(), shared.clone());
            }
        }
        out
    });
    let Some(keys) = accepted.get(tool) else {
        return Ok(());
    };
    let unknown: Vec<&str> = args
        .keys()
        .map(String::as_str)
        .filter(|k| !keys.contains(*k))
        .collect();
    if unknown.is_empty() {
        return check_action(tool, args);
    }
    let list = keys.iter().map(String::as_str).collect::<Vec<_>>();
    Err(format!(
        "Unknown argument{} for {tool}: {}. Accepted: {}.",
        if unknown.len() == 1 { "" } else { "s" },
        unknown.join(", "),
        list.join(", ")
    ))
}

/// Name the valid actions when a tool that needs one gets none, or one it doesn't have.
fn check_action(tool: &str, args: &Map<String, Value>) -> Result<(), String> {
    static ACTIONS: OnceLock<HashMap<String, (Vec<String>, bool)>> = OnceLock::new();
    let tools = ACTIONS.get_or_init(|| {
        tool_definitions()
            .iter()
            .chain(&crate::mcp_predictive_stress::predictive_stress_tool_definitions(true))
            .chain(&crate::mcp_personal_wealth::personal_wealth_tool_definitions(true))
            .filter_map(|def| {
                let schema = &def["inputSchema"];
                let actions = schema["properties"]["action"]["enum"]
                    .as_array()?
                    .iter()
                    .filter_map(|a| a.as_str().map(str::to_string))
                    .collect();
                let required = schema["required"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|k| k == "action"));
                Some((def["name"].as_str()?.to_string(), (actions, required)))
            })
            .collect()
    });
    let Some((actions, required)) = tools.get(tool) else {
        return Ok(());
    };
    let given = args.get("action").and_then(Value::as_str).map(str::trim);
    let problem = match given {
        None | Some("") if !required => return Ok(()),
        None | Some("") => format!("{tool} needs an action."),
        Some(a) if actions.iter().any(|known| known.eq_ignore_ascii_case(a)) => return Ok(()),
        Some(a) => format!("{tool} has no action '{a}'."),
    };
    Err(format!("{problem} Use one of: {}.", actions.join(", ")))
}

fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn req_str(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    opt_str(args, key)
        .map(str::to_string)
        .ok_or_else(|| format!("Missing required string parameter '{key}'."))
}

fn opt_bool(args: &Map<String, Value>, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn opt_bool_strict(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("Parameter '{key}' must be a boolean.")),
    }
}

fn opt_f64(args: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("Parameter '{key}' must be a finite number.")),
    }
}

fn opt_usize(args: &Map<String, Value>, key: &str) -> Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("Parameter '{key}' must be a non-negative integer.")),
    }
}

pub(crate) fn opt_date(args: &Map<String, Value>, key: &str) -> Result<Option<NaiveDate>, String> {
    let Some(raw) = opt_str(args, key) else {
        return Ok(None);
    };
    let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map_err(|_| format!("Parameter '{key}' must be formatted as YYYY-MM-DD."))?;
    validate_market_date(parsed, latest_market_date()).map_err(|e| e.to_string())?;
    Ok(Some(parsed))
}

fn opt_f64_map(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<IndexMap<String, f64>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(obj)) => {
            let mut out = IndexMap::with_capacity(obj.len());
            for (k, v) in obj {
                let Some(num) = v.as_f64().filter(|n| n.is_finite()) else {
                    return Err(format!("Parameter '{key}.{k}' must be a finite number."));
                };
                out.insert(k.clone(), num);
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!(
            "Parameter '{key}' must be an object mapping strings to numbers."
        )),
    }
}

fn opt_string_vec(args: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(format!("Parameter '{key}' must be an array of strings."));
                };
                out.push(s.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("Parameter '{key}' must be an array of strings.")),
    }
}

fn opt_nullable_string(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<Option<String>>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
        Some(_) => Err(format!("Parameter '{key}' must be a string or null.")),
    }
}

fn opt_nullable_f64(args: &Map<String, Value>, key: &str) -> Result<Option<Option<f64>>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|n| Some(Some(n)))
            .ok_or_else(|| format!("Parameter '{key}' must be a finite number or null.")),
    }
}

fn opt_nullable_f64_map(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<Option<IndexMap<String, f64>>>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(_) => opt_f64_map(args, key).map(Some),
    }
}

fn parse_holdings_mode(raw: &str) -> Result<PortfolioHoldingsMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "weights" => Ok(PortfolioHoldingsMode::Weights),
        "shares" => Ok(PortfolioHoldingsMode::Shares),
        other => Err(format!(
            "Invalid holdings_mode '{other}'. Expected 'weights' or 'shares'."
        )),
    }
}

fn parse_weight_mode(args: &Map<String, Value>) -> Result<HorizonWeightMode, String> {
    match opt_str(args, "weight_mode") {
        None | Some("buy_and_hold") => Ok(HorizonWeightMode::BuyAndHold),
        Some("rebalanced") => Ok(HorizonWeightMode::Rebalanced),
        Some(other) => Err(format!(
            "Invalid weight_mode '{other}'. Expected 'buy_and_hold' or 'rebalanced'."
        )),
    }
}

fn parse_language(args: &Map<String, Value>) -> Result<SupportedLanguage, String> {
    match opt_str(args, "language") {
        None | Some("en") | Some("EN") => Ok(SupportedLanguage::En),
        Some("ja") | Some("JA") => Ok(SupportedLanguage::Ja),
        Some(other) => Err(format!(
            "Invalid language '{other}'. Expected 'en' or 'ja'."
        )),
    }
}

fn fmt_pct(x: f64) -> String {
    format!("{:+.2}%", x * 100.0)
}

fn fmt_usd(x: f64) -> String {
    let sign = if x < 0.0 { "-" } else { "+" };
    let abs = x.abs();
    if abs >= 1_000_000.0 {
        format!("{sign}${:.2}M", abs / 1_000_000.0)
    } else if abs >= 1_000.0 {
        format!("{sign}${:.1}k", abs / 1_000.0)
    } else {
        format!("{sign}${abs:.0}")
    }
}

/// Resolve a portfolio reference from MCP tool arguments into a weight-space [`Portfolio`].
/// Supports `portfolio_id`, `portfolio_key` (`"saved:<id>"` or sample key), `portfolio_name`
/// (matching saved portfolios first, then sample books), inline `position_quantities` (auto-MTM),
/// inline `portfolio_holdings`, or falls back to the admin's default saved portfolio (or `msci_world`).
async fn resolve_mcp_portfolio_as_weights(
    state: &AppState,
    args: &Map<String, Value>,
    as_of: Option<NaiveDate>,
) -> Result<(Portfolio, String), String> {
    let resolved = resolve_mcp_portfolio_full(state, args).await?;
    if let Some(ref qtys) = resolved.quantities {
        let mark_date = as_of.unwrap_or_else(latest_market_date);
        let ccy = resolved.currency.as_deref().unwrap_or("USD");
        let marked = mark_book(qtys, mark_date, ccy, state.deps.market.as_ref())
            .await
            .map_err(|e| api_error_text(map_free_engine_error(e)))?;
        let portfolio = Portfolio::new(
            resolved.portfolio.name,
            resolved.portfolio.description,
            marked.weights,
            resolved.benchmark,
        )
        .map_err(|e| e.to_string())?;
        Ok((portfolio, resolved.portfolio_key))
    } else {
        Ok((resolved.portfolio, resolved.portfolio_key))
    }
}

struct McpResolvedPortfolio {
    portfolio: Portfolio,
    portfolio_key: String,
    quantities: Option<IndexMap<String, f64>>,
    default_nav: Option<f64>,
    currency: Option<String>,
    benchmark: Option<String>,
}

async fn find_saved_portfolio_id_by_name(
    state: &AppState,
    name: &str,
) -> Result<Option<String>, String> {
    let target = name.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Ok(None);
    }
    let saved = state
        .store
        .list_portfolios()
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?;

    if let Some(exact) = saved
        .iter()
        .find(|p| p.name.trim().to_ascii_lowercase() == target)
    {
        return Ok(Some(exact.id.clone()));
    }
    let partial: Vec<&SavedPortfolioRecord> = saved
        .iter()
        .filter(|p| p.name.trim().to_ascii_lowercase().contains(&target))
        .collect();
    if partial.len() == 1 {
        return Ok(Some(partial[0].id.clone()));
    }
    if partial.len() > 1 {
        let names: Vec<String> = partial
            .iter()
            .map(|p| format!("'{}' (id={})", p.name, p.id))
            .collect();
        return Err(format!(
            "Ambiguous portfolio_name '{name}'. Matching saved portfolios: {}. Pass portfolio_id instead.",
            names.join(", ")
        ));
    }
    Ok(None)
}

async fn resolve_mcp_portfolio_full(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<McpResolvedPortfolio, String> {
    let excludes_proxies = opt_bool(args, "include_proxies") == Some(false);
    let has_inline_book =
        args.contains_key("portfolio_holdings") || args.contains_key("position_quantities");
    let mut raw_id = opt_str(args, "portfolio_id")
        .or_else(|| opt_str(args, "saved_portfolio_id"))
        .map(|s| s.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX).unwrap_or(s))
        .or_else(|| {
            opt_str(args, "portfolio_key").and_then(|k| k.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX))
        })
        .map(str::to_string);
    if raw_id.is_none() && excludes_proxies && !has_inline_book {
        if let Some(name) = opt_str(args, "portfolio_name") {
            raw_id = find_saved_portfolio_id_by_name(state, name).await?;
        }
    }
    let raw_id = raw_id.as_deref();

    let inline_holdings = opt_f64_map(args, "portfolio_holdings")?;
    let inline_quantities = opt_f64_map(args, "position_quantities")?;
    let explicit_benchmark = opt_str(args, "benchmark").map(|s| s.to_ascii_uppercase());

    // First-class Portfolio Group, multi-portfolio, snapshot, position-subset, or dynamic tag-filter resolution server-side!
    let has_tag_filter = args.get("tag_filter").is_some_and(|v| !v.is_null());
    let has_position_ids = args
        .get("position_ids")
        .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
    let has_group_selector = opt_str(args, "group_id").is_some()
        || opt_str(args, "dynamic_group_id").is_some()
        || args
            .get("portfolio_ids")
            .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        || has_tag_filter
        || has_position_ids
        || opt_str(args, "snapshot_id").is_some()
        // Only saved books carry risk proxies; sample and inline books have none to exclude.
        || (excludes_proxies && raw_id.is_some());
    if has_group_selector {
        if inline_quantities.is_some() {
            return Err(
                "'position_quantities' cannot be combined with a group, tag, position or snapshot selector."
                    .to_string(),
            );
        }
        let parsed_tag_filter = match args.get("tag_filter") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'tag_filter' expression: {e}"))?,
            ),
        };
        let sel = nami_core::wealth::UnifiedPortfolioSelector {
            portfolio_id: raw_id.map(str::to_string),
            group_id: opt_str(args, "group_id").map(str::to_string),
            dynamic_group_id: opt_str(args, "dynamic_group_id").map(str::to_string),
            portfolio_ids: opt_string_vec(args, "portfolio_ids")?.unwrap_or_default(),
            tag_filter: parsed_tag_filter,
            position_ids: opt_string_vec(args, "position_ids")?.unwrap_or_default(),
            snapshot_id: opt_str(args, "snapshot_id").map(str::to_string),
            portfolio_key: opt_str(args, "portfolio_key")
                .filter(|k| !k.starts_with(SAVED_PORTFOLIO_KEY_PREFIX))
                .map(str::to_string),
            portfolio_holdings: inline_holdings,
            portfolio_name: opt_str(args, "portfolio_name").map(str::to_string),
            reporting_currency: opt_str(args, "reporting_currency").map(str::to_string),
            as_of_date: opt_date(args, "as_of_date")?,
            include_proxies: !excludes_proxies,
            privacy_mode: opt_bool(args, "privacy_mode").unwrap_or(false),
        };
        let (resolved, val) = crate::wealth_service::evaluate_selector_mtm(
            state,
            &sel,
            std::collections::HashMap::new(),
        )
        .await
        .map_err(api_error_text)?;
        let benchmark = explicit_benchmark.or(resolved.benchmark);
        let portfolio =
            crate::wealth_service::risk_portfolio_from_valuation(&val, benchmark.clone())
                .map_err(api_error_text)?;
        let key = sel
            .group_id
            .or(sel.dynamic_group_id)
            .map(|g| format!("group:{g}"))
            .or_else(|| sel.portfolio_id.map(|p| format!("saved:{p}")))
            .unwrap_or_else(|| "group:dynamic".to_string());
        return Ok(McpResolvedPortfolio {
            portfolio,
            portfolio_key: key,
            quantities: None,
            default_nav: Some(val.modeled_capital()),
            currency: Some(val.reporting_currency),
            benchmark,
        });
    }

    if let Some(saved_id) = raw_id {
        let saved = resolve_saved_portfolio(state, saved_id)
            .await
            .map_err(api_error_text)?;
        let benchmark = explicit_benchmark.or_else(|| saved.portfolio.benchmark.clone());
        return Ok(McpResolvedPortfolio {
            portfolio: saved.portfolio,
            portfolio_key: saved.portfolio_key,
            quantities: saved.position_quantities,
            default_nav: saved.default_nav,
            currency: saved.reporting_currency,
            benchmark,
        });
    }

    if let Some(qtys) = inline_quantities {
        let (quantities, errors) = validate_quantities(&qtys);
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let total: f64 = quantities.values().sum();
        let provisional: IndexMap<String, f64> = quantities
            .iter()
            .map(|(t, &q)| (t.clone(), q / total))
            .collect();
        let name = opt_str(args, "portfolio_name")
            .unwrap_or("Custom (MTM)")
            .to_string();
        let portfolio = Portfolio::new(
            name,
            "Ad-hoc mark-to-market shares portfolio",
            provisional,
            explicit_benchmark.clone(),
        )
        .map_err(|e| e.to_string())?;
        return Ok(McpResolvedPortfolio {
            portfolio,
            portfolio_key: "custom".to_string(),
            quantities: Some(quantities),
            default_nav: None,
            currency: Some("USD".to_string()),
            benchmark: explicit_benchmark,
        });
    }

    if let Some(raw_holdings) = inline_holdings {
        let (holdings, errors) = validate_holdings(&raw_holdings);
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let name = opt_str(args, "portfolio_name")
            .unwrap_or("Custom portfolio")
            .to_string();
        let portfolio = Portfolio::new(
            name,
            "Ad-hoc weight portfolio",
            holdings,
            explicit_benchmark.clone(),
        )
        .map_err(|e| e.to_string())?;
        return Ok(McpResolvedPortfolio {
            portfolio,
            portfolio_key: "custom".to_string(),
            quantities: None,
            default_nav: None,
            currency: None,
            benchmark: explicit_benchmark,
        });
    }

    if let Some(name) = opt_str(args, "portfolio_name") {
        if let Some(saved_id) = find_saved_portfolio_id_by_name(state, name).await? {
            let saved = resolve_saved_portfolio(state, &saved_id)
                .await
                .map_err(api_error_text)?;
            let benchmark = explicit_benchmark.or_else(|| saved.portfolio.benchmark.clone());
            return Ok(McpResolvedPortfolio {
                portfolio: saved.portfolio,
                portfolio_key: saved.portfolio_key,
                quantities: saved.position_quantities,
                default_nav: saved.default_nav,
                currency: saved.reporting_currency,
                benchmark,
            });
        }
        let samples = sample_portfolios().map_err(|e| e.to_string())?;
        let lower = name.to_ascii_lowercase();
        if let Some((key, sample)) = samples
            .iter()
            .find(|(k, p)| k.to_ascii_lowercase() == lower || p.name.to_ascii_lowercase() == lower)
        {
            let benchmark = explicit_benchmark.or_else(|| sample.benchmark.clone());
            return Ok(McpResolvedPortfolio {
                portfolio: sample.clone(),
                portfolio_key: key.clone(),
                quantities: None,
                default_nav: None,
                currency: None,
                benchmark,
            });
        }
        return Err(format!(
            "No saved or sample portfolio matched '{name}'. Call list_portfolios to see available portfolios."
        ));
    }

    if let Some(key) = opt_str(args, "portfolio_key") {
        let samples = sample_portfolios().map_err(|e| e.to_string())?;
        let Some(sample) = samples.get(key) else {
            return Err(format!(
                "Unknown sample portfolio_key '{key}'. Call list_portfolios to see valid keys."
            ));
        };
        let benchmark = explicit_benchmark.or_else(|| sample.benchmark.clone());
        return Ok(McpResolvedPortfolio {
            portfolio: sample.clone(),
            portfolio_key: key.to_string(),
            quantities: None,
            default_nav: None,
            currency: None,
            benchmark,
        });
    }

    // No explicit portfolio provided: prefer admin's default saved portfolio if configured.
    if let Ok(saved_list) = state.store.list_portfolios().await {
        if let Some(default_rec) = saved_list.into_iter().find(|p| p.is_default) {
            let saved = resolve_saved_portfolio(state, &default_rec.id)
                .await
                .map_err(api_error_text)?;
            let benchmark = explicit_benchmark.or_else(|| saved.portfolio.benchmark.clone());
            return Ok(McpResolvedPortfolio {
                portfolio: saved.portfolio,
                portfolio_key: saved.portfolio_key,
                quantities: saved.position_quantities,
                default_nav: saved.default_nav,
                currency: saved.reporting_currency,
                benchmark,
            });
        }
    }

    let samples = sample_portfolios().map_err(|e| e.to_string())?;
    let sample = samples
        .get("msci_world")
        .ok_or_else(|| "Default sample portfolio 'msci_world' missing.".to_string())?;
    let benchmark = explicit_benchmark.or_else(|| sample.benchmark.clone());
    Ok(McpResolvedPortfolio {
        portfolio: sample.clone(),
        portfolio_key: "msci_world".to_string(),
        quantities: None,
        default_nav: None,
        currency: None,
        benchmark,
    })
}

// Discovery and plan previews perform no portfolio operation. A slow audit
// store should not stall either. Every operation itself still awaits its audit.
const MAX_DISCOVERY_WRITES: u32 = 16;
static DISCOVERY_WRITES: Semaphore = Semaphore::const_new(MAX_DISCOVERY_WRITES as usize);

async fn submit_discovery_audit(
    slots: &'static Semaphore,
    write: impl std::future::Future<Output = ()> + Send + 'static,
) {
    use futures_util::FutureExt;

    let Ok(slot) = slots.try_acquire() else {
        // Backpressure keeps the number of detached writes bounded without dropping entries.
        return write.await;
    };
    let mut write = Box::pin(write);
    if write.as_mut().now_or_never().is_none() {
        tokio::spawn(async move {
            write.await;
            drop(slot);
        });
    }
}

/// Called once after the HTTP listener has drained in-flight requests.
pub async fn drain_discovery_audits() {
    if tokio::time::timeout(
        Duration::from_secs(5),
        DISCOVERY_WRITES.acquire_many(MAX_DISCOVERY_WRITES),
    )
    .await
    .is_err()
    {
        tracing::warn!("Timed out draining pending MCP discovery audit writes");
    }
}

async fn handle_tools_call(
    state: &AppState,
    ctx: &RequestContext,
    caller: &McpCaller,
    origin: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((JSONRPC_INVALID_PARAMS, "Missing tool 'name'.".to_string()));
    };
    let empty_args = Map::new();
    let args = match params.get("arguments") {
        None => &empty_args,
        Some(Value::Object(args)) => args,
        Some(_) => {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Tool 'arguments' must be a JSON object.".to_string(),
            ))
        }
    };

    if name == crate::mcp_gateway::GATEWAY_EXECUTE_TOOL {
        let known_names = &crate::mcp_gateway::catalog(&state.config).names;
        let resp = Box::pin(crate::mcp_gateway::handle_gateway_execute(
            state,
            ctx,
            caller,
            origin,
            args,
            known_names,
        ))
        .await;
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        let audit = state.audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx));
        if args.get("dry_run").and_then(Value::as_bool) == Some(true) {
            submit_discovery_audit(&DISCOVERY_WRITES, audit).await;
        } else {
            audit.await;
        }
        return Ok(resp);
    }

    Box::pin(dispatch_single_tool(state, ctx, caller, origin, name, args)).await
}

/// Dispatch any single underlying MCP tool (used identically by direct `tools/call`
/// and by `nami_execute` pipeline steps so feature flags, OAuth scopes, metering, and
/// audit logging are never bypassed).
pub(crate) async fn dispatch_single_tool(
    state: &AppState,
    ctx: &RequestContext,
    caller: &McpCaller,
    origin: &str,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, (i64, String)> {
    if name == crate::mcp_gateway::GATEWAY_SEARCH_TOOL {
        let resp = crate::mcp_gateway::handle_gateway_search(state, caller, origin, args);
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        let audit = state.audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx));
        submit_discovery_audit(&DISCOVERY_WRITES, audit).await;
        return Ok(resp);
    }

    if crate::mcp_personal_wealth::is_personal_wealth_tool(name) {
        if !state.config.personal_wealth_enabled {
            return Ok(tool_err(
                "[feature_disabled / HTTP 404] Personal Wealth Planning is disabled (PERSONAL_WEALTH_ENABLED=false)."
                    .to_string(),
            ));
        }
        if let Err(scope_err) = crate::mcp_wealth::check_tool_scope(caller, name, args) {
            return Ok(tool_err(scope_err));
        }
        if let Err(msg) = check_known_arguments(name, args) {
            return Ok(tool_err(msg));
        }
        let resp = Box::pin(crate::mcp_personal_wealth::dispatch_personal_wealth_tool(
            state,
            caller,
            name,
            args,
            Some(ctx),
        ))
        .await;
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        state
            .audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx))
            .await;
        return Ok(resp);
    }

    if let Err(scope_err) = crate::mcp_wealth::check_tool_scope(caller, name, args) {
        return Ok(tool_err(scope_err));
    }

    if let Err(msg) = check_known_arguments(name, args) {
        return Ok(tool_err(msg));
    }

    if crate::mcp_analysis::is_interactive_analysis_tool(name) {
        if !state.config.interactive_analysis_enabled {
            return Ok(tool_err(
                "[feature_disabled / HTTP 404] Interactive portfolio analysis is disabled (INTERACTIVE_ANALYSIS_ENABLED=false)."
                    .to_string(),
            ));
        }
        let total_tools =
            advertised_tool_definitions_for_mode(&state.config, state.config.mcp_tool_mode).len();
        let outcome = Box::pin(crate::mcp_analysis::dispatch_interactive_analysis_tool(
            state,
            origin,
            name,
            &Value::Object(args.clone()),
            total_tools,
            Some(ctx),
        ))
        .await;
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        state
            .audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx))
            .await;
        return Ok(match outcome {
            Ok(out) => {
                let mut payload = tool_ok(out.text, out.structured);
                if let (Some(meta), Some(obj)) = (out.meta, payload.as_object_mut()) {
                    obj.insert("_meta".to_string(), meta);
                }
                payload
            }
            Err(msg) => tool_err(msg),
        });
    }

    if crate::mcp_predictive_stress::is_predictive_stress_tool(name) {
        let resp = Box::pin(
            crate::mcp_predictive_stress::dispatch_predictive_stress_tool(
                state,
                caller,
                name,
                args,
                Some(ctx),
            ),
        )
        .await;
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        state
            .audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx))
            .await;
        return Ok(resp);
    }

    if name == "run_monte_carlo" {
        let resp = Box::pin(tool_run_monte_carlo(state, ctx, args)).await;
        let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
        state
            .audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx))
            .await;
        return Ok(resp);
    }

    let outcome = match name {
        "list_portfolios" => tool_list_portfolios(state, args).await,
        "get_portfolio" => tool_get_portfolio(state, args).await,
        "create_portfolio" => Box::pin(tool_create_portfolio(state, ctx, args)).await,
        "update_portfolio" => Box::pin(tool_update_portfolio(state, ctx, args)).await,
        "delete_portfolio" => tool_delete_portfolio(state, ctx, args).await,
        "save_portfolio_snapshot" => tool_save_portfolio_snapshot(state, ctx, args).await,
        "profile_portfolio" => Box::pin(tool_profile_portfolio(state, ctx, args)).await,
        "run_stress_pack" => Box::pin(tool_run_stress_pack(state, ctx, args)).await,
        "replay_historical_events" => {
            Box::pin(tool_replay_historical_events(state, ctx, args)).await
        }
        "complete_factor_shocks" => Box::pin(tool_complete_factor_shocks(state, ctx, args)).await,
        "compute_horizon_path" => Box::pin(tool_compute_horizon_path(state, ctx, args)).await,
        "optimize_portfolio" => Box::pin(tool_optimize_portfolio(state, ctx, args)).await,
        "run_stress_scenario" => Box::pin(tool_run_stress_scenario(state, ctx, args)).await,
        "adjust_scenario_shocks" => Box::pin(tool_adjust_scenario_shocks(state, ctx, args)).await,
        "run_horizon_scenario" => Box::pin(tool_run_horizon_scenario(state, ctx, args)).await,
        "list_factors_and_samples" => tool_list_factors_and_samples(args),
        "list_saved_scenarios" => tool_list_saved_scenarios(state, args).await,
        "get_saved_scenario" => tool_get_saved_scenario(state, args).await,
        "search" => tool_search(state, origin, args).await,
        "fetch" => tool_fetch(state, origin, args).await,
        other => {
            match Box::pin(crate::mcp_wealth::dispatch_wealth_tool(
                state, ctx, other, args,
            ))
            .await
            {
                Ok(Some((text, structured))) => Ok(ToolOutcome { text, structured }),
                Ok(None) => {
                    return Err((JSONRPC_INVALID_PARAMS, format!("Unknown tool '{other}'.")));
                }
                Err(msg) => Err(msg),
            }
        }
    };

    let audit_target = format!("{}:{}:{}", caller.auth_method, caller.client_id, name);
    state
        .audit("mcp.tool_call", "mcp_tool", Some(audit_target), Some(ctx))
        .await;

    Ok(match outcome {
        Ok(res) => tool_ok(res.text, res.structured),
        Err(err_msg) => tool_err(err_msg),
    })
}

async fn tool_run_monte_carlo(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Value {
    if let Err(err) = state.check_llm_limit(ctx) {
        return tool_err(api_error_text(err));
    }
    let req: crate::monte_carlo_service::MonteCarloRequest =
        match serde_json::from_value(Value::Object(args.clone())) {
            Ok(r) => r,
            Err(err) => {
                return tool_err(format!("Invalid run_monte_carlo arguments: {err}"));
            }
        };
    let result = match crate::monte_carlo_service::execute_monte_carlo(state, &req, None).await {
        Ok(r) => r,
        Err(err) => return tool_err(api_error_text(err)),
    };
    let text = crate::monte_carlo_service::format_monte_carlo_summary(&result);
    let structured = match serde_json::to_value(&result) {
        Ok(v) => v,
        Err(err) => return tool_err(format!("Failed to serialize Monte Carlo result: {err}")),
    };
    let mut payload = tool_ok(text, structured);
    if state.config.interactive_analysis_enabled {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "_meta".to_string(),
                crate::monte_carlo_service::build_monte_carlo_chart_meta(&result),
            );
        }
    }
    payload
}

// ---------------------------------------------------------------------------
// Tool Implementations — Portfolio CRUD & Snapshots
// ---------------------------------------------------------------------------

async fn tool_list_portfolios(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let include_samples = opt_bool(args, "include_samples").unwrap_or(true);
    let saved = state
        .store
        .list_portfolios()
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?;

    let saved_json: Vec<Value> = saved
        .iter()
        .map(|p| {
            let n_positions = if p.holdings_mode == PortfolioHoldingsMode::Shares {
                p.position_quantities.as_ref().map_or(0, IndexMap::len)
            } else {
                p.holdings.len()
            };
            json!({
                "id": p.id,
                "portfolio_key": format!("{SAVED_PORTFOLIO_KEY_PREFIX}{}", p.id),
                "name": p.name,
                "description": p.description,
                "holdings_mode": p.holdings_mode,
                "n_positions": n_positions,
                "holdings": p.holdings,
                "position_quantities": p.position_quantities,
                "benchmark": p.benchmark,
                "default_nav": p.default_nav,
                "reporting_currency": p.reporting_currency,
                "tags": p.tags,
                "is_default": p.is_default,
                "created_at": p.created_at,
                "updated_at": p.updated_at,
            })
        })
        .collect();

    let mut samples_json = Vec::new();
    if include_samples {
        let samples = sample_portfolios().map_err(|e| e.to_string())?;
        for (key, p) in samples {
            samples_json.push(json!({
                "key": key,
                "name": p.name,
                "description": p.description,
                "n_positions": p.holdings.len(),
                "benchmark": p.benchmark,
                "holdings": p.holdings,
            }));
        }
    }

    let mut md = String::new();
    let _ = writeln!(md, "### Saved Admin Portfolios ({})", saved.len());
    if saved.is_empty() {
        let _ = writeln!(
            md,
            "No saved portfolios yet. Use `create_portfolio` to store your own book (weights or share quantities)."
        );
    } else {
        for p in &saved {
            let n_pos = if p.holdings_mode == PortfolioHoldingsMode::Shares {
                p.position_quantities.as_ref().map_or(0, IndexMap::len)
            } else {
                p.holdings.len()
            };
            let def_tag = if p.is_default { " [default]" } else { "" };
            let bench = p
                .benchmark
                .as_deref()
                .map(|b| format!(" · bench {b}"))
                .unwrap_or_default();
            let _ = writeln!(
                md,
                "- **{}** (`{}`){def_tag} — {} mode, {n_pos} positions{bench}",
                p.name,
                p.id,
                p.holdings_mode.as_str()
            );
        }
    }
    if include_samples {
        let _ = writeln!(md, "\n### Sample Portfolios ({})", samples_json.len());
        for s in &samples_json {
            let _ = writeln!(
                md,
                "- **{}** (`{}`) — {} positions",
                s["name"].as_str().unwrap_or(""),
                s["key"].as_str().unwrap_or(""),
                s["n_positions"].as_u64().unwrap_or(0),
            );
        }
    }

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "saved_portfolios": saved_json,
            "sample_portfolios": samples_json,
        }),
    })
}

/// Marks the snapshots that a later one of their date replaces, so that a reader does not add up
/// cash flows that no longer count.
fn marked_snapshots(newest_first: &[PortfolioSnapshotRecord]) -> serde_json::Result<Vec<Value>> {
    let in_effect = PortfolioSnapshotRecord::in_effect(newest_first.to_vec());
    newest_first
        .iter()
        .map(|snapshot| {
            let mut value = serde_json::to_value(snapshot)?;
            if !in_effect.iter().any(|kept| kept.id == snapshot.id) {
                value["replaced"] = json!(true);
            }
            Ok(value)
        })
        .collect()
}

async fn tool_get_portfolio(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let raw_id = opt_str(args, "portfolio_id")
        .or_else(|| opt_str(args, "saved_portfolio_id"))
        .map(|s| s.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX).unwrap_or(s))
        .or_else(|| {
            opt_str(args, "portfolio_key").and_then(|k| k.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX))
        });

    let matched_saved_id = if let Some(id) = raw_id {
        Some(id.to_string())
    } else if let Some(name) = opt_str(args, "portfolio_name") {
        find_saved_portfolio_id_by_name(state, name).await?
    } else {
        None
    };

    if let Some(id) = matched_saved_id {
        let rec = state
            .store
            .get_portfolio(&id)
            .await
            .map_err(|e| api_error_text(map_store_error(e)))?
            .ok_or_else(|| format!("Saved portfolio '{id}' not found."))?;
        let snapshots = state
            .store
            .list_snapshots(&id)
            .await
            .map_err(|e| api_error_text(map_store_error(e)))?;

        let mut md = format!(
            "### {} (`{}`)\nMode: `{}` · Default: `{}`",
            rec.name,
            rec.id,
            rec.holdings_mode.as_str(),
            rec.is_default
        );
        if let Some(ref b) = rec.benchmark {
            let _ = write!(md, " · Benchmark: `{b}`");
        }
        if let Some(nav) = rec.default_nav {
            let _ = write!(md, " · Default NAV: ${nav:.0}");
        }
        let _ = writeln!(md);
        if !rec.description.is_empty() {
            let _ = writeln!(md, "{}\n", rec.description);
        }
        if rec.holdings_mode == PortfolioHoldingsMode::Shares {
            if let Some(ref qtys) = rec.position_quantities {
                let _ = writeln!(md, "**Positions (shares):**");
                for (t, q) in qtys {
                    let _ = writeln!(md, "- `{t}`: {q}");
                }
            }
        } else if !rec.holdings.is_empty() {
            let _ = writeln!(md, "**Holdings (weights):**");
            for (t, w) in &rec.holdings {
                let _ = writeln!(md, "- `{t}`: {:.2}%", w * 100.0);
            }
        }
        let marked = marked_snapshots(&snapshots).map_err(|e| e.to_string())?;
        if !snapshots.is_empty() {
            let _ = writeln!(md, "\n**Snapshots ({}):**", snapshots.len());
            for (s, value) in snapshots.iter().zip(&marked).take(10) {
                let replaced = if value.get("replaced").is_some() {
                    ", replaced by a later one"
                } else {
                    ""
                };
                let _ = writeln!(
                    md,
                    "- `{}` ({}, {} holdings{replaced}) {}",
                    s.id,
                    s.as_of_date.format("%Y-%m-%d"),
                    s.holdings.len(),
                    s.notes
                );
            }
        }

        return Ok(ToolOutcome {
            text: md,
            structured: json!({
                "kind": "saved",
                "portfolio": rec,
                "snapshots": marked,
            }),
        });
    }

    let samples = sample_portfolios().map_err(|e| e.to_string())?;
    let sample_lookup = opt_str(args, "portfolio_key").or_else(|| opt_str(args, "portfolio_name"));
    let Some(query) = sample_lookup else {
        return Err(
            "Provide portfolio_id, portfolio_name, or portfolio_key to fetch a portfolio."
                .to_string(),
        );
    };
    let lower = query.to_ascii_lowercase();
    let Some((key, sample)) = samples
        .iter()
        .find(|(k, p)| k.to_ascii_lowercase() == lower || p.name.to_ascii_lowercase() == lower)
    else {
        return Err(format!("No saved or sample portfolio matched '{query}'."));
    };

    let mut md = format!(
        "### {} (sample `{key}`)\n{}\n\n**Holdings:**\n",
        sample.name, sample.description
    );
    for (t, w) in &sample.holdings {
        let _ = writeln!(md, "- `{t}`: {:.2}%", w * 100.0);
    }

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "kind": "sample",
            "key": key,
            "name": sample.name,
            "description": sample.description,
            "benchmark": sample.benchmark,
            "holdings": sample.holdings,
        }),
    })
}

async fn tool_create_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let name = req_str(args, "name")?;
    let description = opt_str(args, "description").unwrap_or("").to_string();
    let owner_label = opt_str(args, "owner_label").map(str::to_string);
    let holdings = opt_f64_map(args, "holdings")?.unwrap_or_default();
    let position_quantities = opt_f64_map(args, "position_quantities")?;
    let holdings_mode = opt_str(args, "holdings_mode")
        .map(parse_holdings_mode)
        .transpose()?;
    let benchmark = opt_str(args, "benchmark").map(str::to_string);
    let default_nav = opt_f64(args, "default_nav")?;
    let reporting_currency = opt_str(args, "reporting_currency").map(str::to_string);
    let tags = opt_string_vec(args, "tags")?.unwrap_or_default();
    let is_default = opt_bool(args, "is_default").unwrap_or(false);

    let req = SavePortfolioRequest {
        name,
        description,
        owner_label,
        holdings_mode,
        holdings,
        position_quantities,
        positions: opt_positions(args)?.unwrap_or_default(),
        benchmark,
        default_nav,
        reporting_currency,
        tags,
        is_default,
        archived: opt_bool(args, "archived").unwrap_or(false),
        account: opt_str(args, "account").map(str::to_string),
        brokerage: opt_str(args, "brokerage").map(str::to_string),
        tax_wrapper: opt_str(args, "tax_wrapper").map(str::to_string),
        sort_order: 0,
        portfolio_role: opt_typed(args, "portfolio_role")?.unwrap_or_default(),
    };

    let created = create_validated_portfolio(state, req, Some(ctx))
        .await
        .map_err(api_error_text)?;

    let n_pos = if created.holdings_mode == PortfolioHoldingsMode::Shares {
        created
            .position_quantities
            .as_ref()
            .map_or(0, IndexMap::len)
    } else {
        created.holdings.len()
    };
    let md = format!(
        "Created saved portfolio **{}** (`{}`) — mode `{}`, {} positions{}.",
        created.name,
        created.id,
        created.holdings_mode.as_str(),
        n_pos,
        if created.is_default {
            " (set as default)"
        } else {
            ""
        }
    );

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "portfolio": created,
            "portfolio_key": format!("{SAVED_PORTFOLIO_KEY_PREFIX}{}", created.id),
        }),
    })
}

async fn tool_update_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let raw_id = req_str(args, "portfolio_id")?;
    let portfolio_id = raw_id
        .strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX)
        .unwrap_or(&raw_id)
        .to_string();

    let holdings_mode = match opt_str(args, "holdings_mode") {
        Some(raw) => Some(parse_holdings_mode(raw)?),
        None => None,
    };

    let req = UpdatePortfolioRequest {
        name: opt_str(args, "name").map(str::to_string),
        description: args
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        owner_label: opt_nullable_string(args, "owner_label")?,
        holdings_mode,
        holdings: opt_f64_map(args, "holdings")?,
        position_quantities: opt_nullable_f64_map(args, "position_quantities")?,
        positions: opt_positions(args)?,
        benchmark: opt_nullable_string(args, "benchmark")?,
        default_nav: opt_nullable_f64(args, "default_nav")?,
        reporting_currency: opt_nullable_string(args, "reporting_currency")?,
        tags: opt_string_vec(args, "tags")?,
        is_default: opt_bool(args, "is_default"),
        archived: opt_bool(args, "archived"),
        account: opt_nullable_string(args, "account")?,
        brokerage: opt_nullable_string(args, "brokerage")?,
        tax_wrapper: opt_nullable_string(args, "tax_wrapper")?,
        sort_order: None,
        portfolio_role: opt_typed(args, "portfolio_role")?,
    };

    let updated = update_validated_portfolio(state, &portfolio_id, req, Some(ctx))
        .await
        .map_err(api_error_text)?;

    let mut snapshot_record = None;
    let has_snap_content = !updated.holdings.is_empty()
        || !updated.positions.is_empty()
        || updated
            .position_quantities
            .as_ref()
            .is_some_and(|q| !q.is_empty());
    if opt_bool(args, "save_snapshot").unwrap_or(false) && has_snap_content {
        let snap_date = opt_date(args, "snapshot_date")?.unwrap_or_else(latest_market_date);
        let snap_notes = opt_str(args, "snapshot_notes").unwrap_or("").to_string();
        let snap_req = PortfolioSnapshotRequest {
            as_of_date: snap_date,
            holdings: updated.holdings.clone(),
            holdings_mode: updated.holdings_mode,
            position_quantities: updated.position_quantities.clone(),
            positions: updated.positions.clone(),
            reporting_currency: updated.reporting_currency.clone(),
            nav: None,
            gross_assets: None,
            total_liabilities: None,
            mark_prices: None,
            fx_rates: None,
            cash_flows: Vec::new(),
            corporate_action_basis: None,
            snapshot_provenance: Some("recorded_point_in_time".to_string()),
            effective_pricing_date: None,
            effective_fx_date: None,
            // New holdings say nothing about the cash flows of the day, so those keep counting.
            replaces_same_date: Some(false),
            notes: snap_notes,
            owner_label: updated.owner_label.clone(),
        };
        let snap = create_validated_snapshot(state, &portfolio_id, snap_req, Some(ctx))
            .await
            .map_err(api_error_text)?;
        snapshot_record = Some(snap);
    }

    let snap_msg = snapshot_record
        .as_ref()
        .map(|s| {
            format!(
                " and saved snapshot `{}` for {}",
                s.id,
                s.as_of_date.format("%Y-%m-%d")
            )
        })
        .unwrap_or_default();

    Ok(ToolOutcome {
        text: format!(
            "Updated portfolio **{}** (`{}`){snap_msg}.",
            updated.name, updated.id
        ),
        structured: json!({
            "portfolio": updated,
            "snapshot": snapshot_record,
        }),
    })
}

async fn tool_delete_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let raw_id = req_str(args, "portfolio_id")?;
    let portfolio_id = raw_id
        .strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX)
        .unwrap_or(&raw_id)
        .to_string();
    if !opt_bool(args, "confirm").unwrap_or(false) {
        return Err(
            "Deletion requires confirm=true. Ask the user to confirm before deleting a saved portfolio."
                .to_string(),
        );
    }

    let existing = state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?
        .ok_or_else(|| format!("Saved portfolio '{portfolio_id}' not found."))?;

    let removed_snapshots = state
        .store
        .delete_portfolio(&portfolio_id)
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?;
    state
        .audit(
            "portfolio.delete",
            "portfolio",
            Some(portfolio_id.clone()),
            Some(ctx),
        )
        .await;

    Ok(ToolOutcome {
        text: format!(
            "Deleted saved portfolio **{}** (`{}`) along with {removed_snapshots} snapshot(s).",
            existing.name, portfolio_id
        ),
        structured: json!({
            "deleted": true,
            "portfolio_id": portfolio_id,
            "portfolio_name": existing.name,
            "snapshots_deleted": removed_snapshots,
        }),
    })
}

async fn tool_save_portfolio_snapshot(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let raw_id = req_str(args, "portfolio_id")?;
    let portfolio_id = raw_id
        .strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX)
        .unwrap_or(&raw_id)
        .to_string();

    let as_of_date = opt_date(args, "as_of_date")?.unwrap_or_else(latest_market_date);
    let existing = state
        .store
        .get_portfolio(&portfolio_id)
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?
        .ok_or_else(|| format!("Saved portfolio '{portfolio_id}' not found."))?;

    let explicit_holdings = opt_f64_map(args, "holdings")?.unwrap_or_default();
    let explicit_qtys = opt_f64_map(args, "position_quantities")?;
    let explicit_positions = opt_positions(args)?.unwrap_or_default();
    let explicit_cash_flows: Vec<nami_core::schemas::SnapshotCashFlow> =
        match args.get("cash_flows") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("Invalid 'cash_flows': {e}"))?,
        };
    let is_shares = !explicit_positions.is_empty()
        || explicit_qtys.as_ref().is_some_and(|q| !q.is_empty())
        || (explicit_holdings.is_empty()
            && (existing.holdings_mode == PortfolioHoldingsMode::Shares
                || !existing.positions.is_empty()
                || existing
                    .position_quantities
                    .as_ref()
                    .is_some_and(|q| !q.is_empty())));

    let req = PortfolioSnapshotRequest {
        as_of_date,
        holdings: if !explicit_holdings.is_empty() {
            explicit_holdings
        } else if !is_shares {
            if existing.holdings.is_empty() {
                return Err(
                    "Provide `holdings`, `position_quantities`, or `positions` to snapshot."
                        .to_string(),
                );
            }
            existing.holdings.clone()
        } else {
            IndexMap::new()
        },
        holdings_mode: if is_shares {
            PortfolioHoldingsMode::Shares
        } else {
            PortfolioHoldingsMode::Weights
        },
        // Left empty when not given: the shared validator then records the portfolio's current
        // units and labels them as such.
        position_quantities: explicit_qtys,
        positions: explicit_positions,
        reporting_currency: opt_str(args, "reporting_currency")
            .map(str::to_string)
            .or_else(|| existing.reporting_currency.clone()),
        nav: args.get("nav").and_then(Value::as_f64),
        gross_assets: args.get("gross_assets").and_then(Value::as_f64),
        total_liabilities: args.get("total_liabilities").and_then(Value::as_f64),
        mark_prices: opt_f64_map(args, "mark_prices")?,
        fx_rates: opt_f64_map(args, "fx_rates")?,
        cash_flows: explicit_cash_flows,
        corporate_action_basis: opt_str(args, "corporate_action_basis").map(str::to_string),
        snapshot_provenance: opt_str(args, "snapshot_provenance").map(str::to_string),
        effective_pricing_date: opt_str(args, "effective_pricing_date").map(str::to_string),
        effective_fx_date: opt_str(args, "effective_fx_date").map(str::to_string),
        replaces_same_date: opt_bool_strict(args, "replaces_same_date")?,
        notes: opt_str(args, "notes").unwrap_or("").to_string(),
        owner_label: opt_str(args, "owner_label").map(str::to_string),
    };
    let snap = create_validated_snapshot(state, &portfolio_id, req, Some(ctx))
        .await
        .map_err(api_error_text)?;

    Ok(ToolOutcome {
        text: format!(
            "Saved {:?} snapshot `{}` for portfolio `{}` as of {} ({} holdings{}).{}",
            snap.holdings_mode,
            snap.id,
            portfolio_id,
            snap.as_of_date.format("%Y-%m-%d"),
            snap.positions.len().max(snap.holdings.len()),
            snap.nav
                .map(|n| format!(
                    ", NAV {:.2} {}",
                    n,
                    snap.reporting_currency.as_deref().unwrap_or("USD")
                ))
                .unwrap_or_default(),
            if snap.replaces_same_date {
                " Earlier snapshots of that date no longer count."
            } else {
                ""
            }
        ),
        structured: json!({ "snapshot": snap }),
    })
}

// ---------------------------------------------------------------------------
// Tool Implementations — Zero-LLM Analytics
// ---------------------------------------------------------------------------

async fn tool_profile_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        if d > latest_market_date() {
            return Err("as_of_date cannot be after the latest NYSE close.".to_string());
        }
    }
    let (portfolio, portfolio_key) = resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    let profile = compute_book_profile_as_of(&state.deps, &portfolio, as_of)
        .await
        .map_err(|e| api_error_text(map_free_engine_error(e)))?;

    let mut sorted_betas: Vec<(&String, &f64)> = profile.factor_exposures.iter().collect();
    sorted_betas.sort_by(|a, b| {
        b.1.abs()
            .partial_cmp(&a.1.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut md = format!(
        "### Factor Profile — {} (as of {})\n1w idiosyncratic ±1σ band: ±{:.2}% · Factors: {}\n\n**Largest factor exposures (β):**\n",
        profile.portfolio_name,
        profile.as_of,
        profile.idio_band_weekly * 100.0,
        profile.n_factors
    );
    for (factor, beta) in sorted_betas.iter().take(10) {
        let _ = writeln!(md, "- `{factor}`: {beta:+.3}");
    }
    let _ = writeln!(md, "\n**Per-name regression fit (top 10 by |weight|):**");
    let mut names = profile.per_name.clone();
    names.sort_by(|a, b| {
        b.weight
            .abs()
            .partial_cmp(&a.weight.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for row in names.iter().take(10) {
        let r2_str = row
            .r2
            .map(|r| format!("{:.1}%", r * 100.0))
            .unwrap_or_else(|| "n/a".to_string());
        let _ = writeln!(
            md,
            "- `{}` ({:.1}%): R²={r2_str}, n_obs={}",
            row.ticker,
            row.weight * 100.0,
            row.n_obs.unwrap_or(0)
        );
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "portfolio_key": portfolio_key,
            "profile": profile,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_run_stress_pack(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        validate_market_date(d, latest_market_date()).map_err(|e| e.to_string())?;
    }
    let (portfolio, portfolio_key) = resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    let benchmark_override = opt_str(args, "benchmark").map(|s| s.to_ascii_uppercase());
    let effective_benchmark = benchmark_override
        .as_deref()
        .or(portfolio.benchmark.as_deref());

    let pack = compute_stress_pack_as_of(&state.deps, &portfolio, effective_benchmark, as_of)
        .await
        .map_err(|e| api_error_text(map_free_engine_error(e)))?;

    let mut md = format!(
        "### 9-Scenario Stress Pack — {} (as of {})\n",
        pack.portfolio_name, pack.as_of
    );
    if let (Some(ref w_name), Some(w_pnl)) =
        (&pack.summary.worst_scenario_name, pack.summary.worst_pnl)
    {
        let _ = writeln!(
            md,
            "Worst: **{w_name}** ({}) · Avg across 9 regimes: {}",
            fmt_pct(w_pnl),
            fmt_pct(pack.summary.avg_pnl)
        );
    }
    if let Some(ref f) = pack.summary.most_fragile_factor {
        let _ = write!(md, "Most fragile factor: `{f}`");
        if let Some(ref t) = pack.summary.most_fragile_ticker {
            let _ = write!(md, " · Most fragile ticker: `{t}`");
        }
        let _ = writeln!(md);
    }
    let _ = writeln!(
        md,
        "\n| Scenario | Portfolio P&L | Active vs Bench | Source |"
    );
    let _ = writeln!(md, "| --- | ---: | ---: | --- |");
    for row in &pack.scenarios {
        let active = row
            .active_return
            .map(fmt_pct)
            .unwrap_or_else(|| "—".to_string());
        let _ = writeln!(
            md,
            "| {} (`{}`) | {} | {} | {} |",
            row.name,
            row.key,
            fmt_pct(row.total_pnl),
            active,
            row.source
        );
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "portfolio_key": portfolio_key,
            "stress_pack": pack,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_replay_historical_events(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        validate_market_date(d, latest_market_date()).map_err(|e| e.to_string())?;
    }
    let (portfolio, portfolio_key) = resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    let tag_filter = opt_str(args, "tag").map(|t| t.to_ascii_lowercase());
    let limit = opt_usize(args, "limit")?.unwrap_or(31).clamp(1, 50);

    let replay = compute_events_replay_as_of(&state.deps, &portfolio, as_of)
        .await
        .map_err(|e| api_error_text(map_free_engine_error(e)))?;

    let mut rows = replay.per_event.clone();
    if let Some(ref tag) = tag_filter {
        rows.retain(|r| r.tags.iter().any(|t| t.to_ascii_lowercase() == *tag));
    }
    rows.sort_by(|a, b| {
        a.replay_pnl
            .partial_cmp(&b.replay_pnl)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.truncate(limit);

    let mut md = format!(
        "### Historical Event Replay — {} (as of {}, showing {} of {} events)\n\n",
        replay.portfolio_name,
        replay.as_of,
        rows.len(),
        replay.per_event.len()
    );
    let _ = writeln!(md, "| Event | Window | Replay P&L | Factors |");
    let _ = writeln!(md, "| --- | --- | ---: | ---: |");
    for r in &rows {
        let _ = writeln!(
            md,
            "| {} (`{}`) | {} → {} | {} | {} |",
            r.name,
            r.event_id,
            r.start_date,
            r.end_date,
            fmt_pct(r.replay_pnl),
            r.n_factors_covered
        );
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "portfolio_key": portfolio_key,
            "portfolio_name": replay.portfolio_name,
            "as_of": replay.as_of,
            "n_factors": replay.n_factors,
            "events": rows,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_complete_factor_shocks(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let anchors = opt_f64_map(args, "anchors")?
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            "Parameter 'anchors' must be a non-empty factor-to-shock object.".to_string()
        })?;
    let horizon_weeks = opt_f64(args, "horizon_weeks")?.unwrap_or(4.0);
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        if d > latest_market_date() {
            return Err("as_of_date cannot be after the latest NYSE close.".to_string());
        }
    }

    let (portfolio, portfolio_key) = resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    let result = compute_shock_completion(
        &state.deps,
        &anchors,
        horizon_weeks,
        None,
        Some(&portfolio),
        as_of,
    )
    .await
    .map_err(|e| api_error_text(map_free_engine_error(e)))?;

    let mut md = format!(
        "### Conditional Shock Completion — {} ({horizon_weeks:.1}w horizon)\nPlausibility: **{:?}** (Mahalanobis d={:.2}, dof={})\n",
        portfolio.name, result.plausibility_band, result.mahalanobis_distance, result.dof
    );
    if let (Some(a_pnl), Some(c_pnl)) = (result.anchored_pnl, result.completed_pnl) {
        let _ = writeln!(
            md,
            "Anchored P&L: {} → Completed P&L: **{}** (implied spillover: {})",
            fmt_pct(a_pnl),
            fmt_pct(c_pnl),
            fmt_pct(c_pnl - a_pnl)
        );
    }
    if !result.top_implied_impacts.is_empty() {
        let _ = writeln!(md, "\n**Top implied factor impacts:**");
        for imp in result.top_implied_impacts.iter().take(6) {
            let _ = writeln!(
                md,
                "- `{}`: implied shock {:+.4}, exposure {:+.2}, P&L {}",
                imp.factor,
                imp.implied_shock,
                imp.exposure,
                fmt_pct(imp.pnl_impact)
            );
        }
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "portfolio_key": portfolio_key,
            "completion": result,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_compute_horizon_path(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let raw_checkpoints = args
        .get("checkpoints")
        .ok_or_else(|| "Missing required parameter 'checkpoints'.".to_string())?;
    let checkpoints: Vec<HorizonCheckpointInput> = serde_json::from_value(raw_checkpoints.clone())
        .map_err(|e| format!("Invalid 'checkpoints' array: {e}"))?;
    let weight_mode = parse_weight_mode(args)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        if d > latest_market_date() {
            return Err("as_of_date cannot be after the latest NYSE close.".to_string());
        }
    }
    let (portfolio, portfolio_key) = resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    let benchmark_override = opt_str(args, "benchmark").map(|s| s.to_ascii_uppercase());
    let effective_benchmark = benchmark_override
        .as_deref()
        .or(portfolio.benchmark.as_deref());
    let narrative = opt_str(args, "narrative").unwrap_or("");

    let resp = compute_horizon_path_free(
        &state.deps,
        &portfolio,
        &portfolio_key,
        &checkpoints,
        weight_mode,
        effective_benchmark,
        as_of,
        "sandbox",
        narrative,
        &[],
    )
    .await
    .map_err(|e| api_error_text(map_free_engine_error(e)))?;

    let md = format_horizon_summary(&resp);
    Ok(ToolOutcome {
        text: md,
        structured: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
    })
}

fn parse_optimization_goal(args: &Map<String, Value>) -> Result<OptimizationGoal, String> {
    match opt_str(args, "goal") {
        None | Some("min_volatility") => Ok(OptimizationGoal::MinVolatility),
        Some("risk_parity") => Ok(OptimizationGoal::RiskParity),
        Some("stress_hardened") => Ok(OptimizationGoal::StressHardened),
        Some("factor_target") => Ok(OptimizationGoal::FactorTarget),
        Some("max_sharpe") => Ok(OptimizationGoal::MaxSharpe),
        Some("track_benchmark") => Ok(OptimizationGoal::TrackBenchmark),
        Some(other) => Err(format!(
            "Invalid goal '{other}'. Expected one of: min_volatility, risk_parity, stress_hardened, factor_target, max_sharpe, track_benchmark."
        )),
    }
}

fn parse_optimization_book_mode(args: &Map<String, Value>) -> Result<OptimizationBookMode, String> {
    match opt_str(args, "book_mode") {
        None | Some("long_only") => Ok(OptimizationBookMode::LongOnly),
        Some("funded_long_short") => Ok(OptimizationBookMode::FundedLongShort),
        Some("dollar_neutral") => Ok(OptimizationBookMode::DollarNeutral),
        Some(other) => Err(format!(
            "Invalid book_mode '{other}'. Expected 'long_only', 'funded_long_short', or 'dollar_neutral'."
        )),
    }
}

fn parse_optimizer_bounds(
    args: &Map<String, Value>,
    key: &str,
) -> Result<IndexMap<String, OptimizerBound>, String> {
    let Some(val) = args.get(key) else {
        return Ok(IndexMap::new());
    };
    if val.is_null() {
        return Ok(IndexMap::new());
    }
    let Some(obj) = val.as_object() else {
        return Err(format!(
            "Parameter '{key}' must be an object mapping keys to {{min, max, target}} bounds."
        ));
    };
    let mut out = IndexMap::with_capacity(obj.len());
    for (k, raw_b) in obj {
        let bound: OptimizerBound = serde_json::from_value(raw_b.clone())
            .map_err(|e| format!("Invalid bound for '{key}.{k}': {e}"))?;
        out.insert(k.clone(), bound);
    }
    Ok(out)
}

fn parse_optimizer_views(args: &Map<String, Value>) -> Result<Vec<OptimizerView>, String> {
    let Some(val) = args.get("views") else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(val.clone()).map_err(|e| format!("Invalid 'views' parameter: {e}"))
}

fn format_optimize_summary(
    resp: &PortfolioOptimizeResponse,
    saved_record: Option<&SavedPortfolioRecord>,
) -> String {
    let mut md = format!(
        "### Portfolio Optimization — {} (factor bar as of {})\n",
        resp.portfolio_name, resp.as_of
    );
    let trade_ready = resp.trade_ready.unwrap_or(resp.feasible);
    let cont_status = resp
        .feasibility_status
        .as_deref()
        .unwrap_or(if resp.feasible {
            "validated_feasible"
        } else {
            "infeasible"
        });
    let req_to_cap = resp
        .requested_constraints
        .as_ref()
        .and_then(|c| c.max_turnover);
    let cap_str = req_to_cap
        .map(|c| format!(" (cap {:.2}%)", c * 100.0))
        .unwrap_or_else(|| " (no cap)".to_string());
    let rounded_summary = resp
        .executable_plan
        .as_ref()
        .map(|p| {
            let r_status = match p.rounded_feasible {
                Some(true) => "trade_ready",
                Some(false) => "blocked",
                None => "unchecked",
            };
            let r_to = p
                .rounded_turnover_one_way
                .map(|v| format!(" ({:.2}% TO)", v * 100.0))
                .unwrap_or_default();
            format!(" · **Rounded plan:** `{r_status}`{r_to}")
        })
        .unwrap_or_default();
    let _ = writeln!(
        md,
        "**Goal:** `{}` · **Mode:** `{}` · **Continuous:** `{}` (`{}`) · **Trade-ready:** `{}`{} · **One-way turnover:** {:.2}%{} (est. cost {:.1} bps{})",
        resp.goal.as_str(),
        resp.book_mode.as_str(),
        cont_status,
        resp.solver_status,
        trade_ready,
        rounded_summary,
        resp.turnover_one_way * 100.0,
        cap_str,
        resp.estimated_cost_bps,
        {
            let ccy = resp.reporting_currency.as_deref().unwrap_or("USD");
            let rep_cost = resp.estimated_cost_reporting.or_else(|| {
                if ccy.eq_ignore_ascii_case("USD") {
                    resp.estimated_cost_usd
                } else {
                    None
                }
            });
            match (rep_cost, resp.estimated_cost_usd) {
                (Some(c), _) if ccy.eq_ignore_ascii_case("USD") => format!(", {}", fmt_usd(-c)),
                (Some(c), Some(usd)) => format!(", -{c:.2} {ccy} ({})", fmt_usd(-usd)),
                (Some(c), None) => format!(", -{c:.2} {ccy}"),
                (None, Some(usd)) => format!(", {}", fmt_usd(-usd)),
                (None, None) => String::new(),
            }
        }
    );
    if let Some(ref m) = resp.run_manifest {
        let _ = writeln!(
            md,
            "**Valuation Basis:** Pricing close `{}` · FX close `{}` · Weekly factor bar `{}` · Basis `{}` ({})",
            m.effective_pricing_date.as_deref().unwrap_or("n/a"),
            m.effective_fx_date.as_deref().unwrap_or("n/a"),
            m.effective_factor_date.as_deref().unwrap_or(&resp.as_of),
            m.holdings_basis,
            m.market_timezone
        );
        if m.proxy_coverage_pct.unwrap_or(0.0) > 0.0
            || m.unmodeled_exposure_pct.unwrap_or(0.0) > 0.0
            || m.unknown_value_count > 0
            || !m.affected_instruments.is_empty()
        {
            let _ = writeln!(
                md,
                "**Completeness:** Proxy {:.1}% · Unmodeled {:.1}% · Unknown-value {} · Affected/Stale {}",
                m.proxy_coverage_pct.unwrap_or(0.0) * 100.0,
                m.unmodeled_exposure_pct.unwrap_or(0.0) * 100.0,
                m.unknown_value_count,
                if m.affected_instruments.is_empty() {
                    "none".to_string()
                } else {
                    m.affected_instruments
                        .iter()
                        .map(|n| format!("{} ({})", n.ticker, n.status))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            );
        }
    }
    let is_relaxed = resp.is_relaxed_illustration.unwrap_or(false);
    if !trade_ready || is_relaxed {
        let min_gap_msg = match (resp.min_required_turnover, req_to_cap) {
            (Some(min_to), Some(cap)) if min_to > cap + 1e-8 => {
                let sug = resp
                    .suggested_min_turnover
                    .map(|s| s * 100.0)
                    .unwrap_or_else(|| nami_math::ceil_pct_2dp(min_to));
                format!(
                    "Effective position limits require at least {:.4}% one-way turnover (suggested cap >= {:.2}%, gap: +{:.2} percentage points above the {:.2}% cap).",
                    min_to * 100.0,
                    sug,
                    (min_to - cap) * 100.0,
                    cap * 100.0
                )
            }
            (Some(min_to), _) => {
                let sug = resp
                    .suggested_min_turnover
                    .map(|s| s * 100.0)
                    .unwrap_or_else(|| nami_math::ceil_pct_2dp(min_to));
                format!(
                    "Minimum required one-way turnover is {:.4}% (suggested cap >= {:.2}%).",
                    min_to * 100.0,
                    sug
                )
            }
            _ => String::new(),
        };
        let _ = writeln!(
            md,
            "\n> **BLOCKED — NOT TRADE-READY:** {}{}",
            if is_relaxed {
                "Relaxed illustration only (cannot be saved as target or exported as executable trades). "
            } else if resp.feasible
                && resp
                    .executable_plan
                    .as_ref()
                    .and_then(|p| p.rounded_feasible)
                    == Some(false)
            {
                "Continuous weights are valid, but rounded share execution failed constraints (cannot be saved or exported as an approved trade plan). "
            } else {
                ""
            },
            min_gap_msg
        );
        for conflict in &resp.conflicting_constraints {
            let _ = writeln!(md, "> - {conflict}");
        }
        if let Some(ref plan) = resp.executable_plan {
            for rd in &plan.rounding_diagnostics {
                let _ = writeln!(md, "> - [{}] {}", rd.constraint, rd.message);
            }
        }
    }
    if let Some(saved) = saved_record {
        let _ = writeln!(
            md,
            "**Saved as new portfolio:** `{}` (`saved:{}`)",
            saved.name, saved.id
        );
    }

    md.push_str("\n| Metric | Current | Optimized | Change |\n| --- | ---: | ---: | ---: |\n");
    let _ = writeln!(
        md,
        "| Annualized Vol | {:.2}% | {:.2}% | {:+.2} pp |",
        resp.current.annualized_vol * 100.0,
        resp.optimized.annualized_vol * 100.0,
        (resp.optimized.annualized_vol - resp.current.annualized_vol) * 100.0
    );
    let _ = writeln!(
        md,
        "| Factor Risk Share | {:.1}% | {:.1}% | {:+.1} pp |",
        resp.current.factor_risk_share * 100.0,
        resp.optimized.factor_risk_share * 100.0,
        (resp.optimized.factor_risk_share - resp.current.factor_risk_share) * 100.0
    );
    let _ = writeln!(
        md,
        "| Worst Stress Pack P&L | {} ({}) | {} ({}) | {:+.2} pp |",
        fmt_pct(resp.current.worst_stress_pnl),
        resp.current.worst_stress_name,
        fmt_pct(resp.optimized.worst_stress_pnl),
        resp.optimized.worst_stress_name,
        (resp.optimized.worst_stress_pnl - resp.current.worst_stress_pnl) * 100.0
    );
    let _ = writeln!(
        md,
        "| Stress Tail CVaR | {} | {} | {:+.2} pp |",
        fmt_pct(resp.current.cvar_stress_pnl),
        fmt_pct(resp.optimized.cvar_stress_pnl),
        (resp.optimized.cvar_stress_pnl - resp.current.cvar_stress_pnl) * 100.0
    );
    if let (Some(cte), Some(ote)) = (resp.current.tracking_error, resp.optimized.tracking_error) {
        let _ = writeln!(
            md,
            "| Tracking Error vs {} | {:.2}% | {:.2}% | {:+.2} pp |",
            resp.benchmark_ticker.as_deref().unwrap_or("benchmark"),
            cte * 100.0,
            ote * 100.0,
            (ote - cte) * 100.0
        );
    }
    let _ = writeln!(
        md,
        "| Diversification Ratio / Effective Bets | {:.2}x / {:.1} | {:.2}x / {:.1} | — |",
        resp.current.diversification_ratio,
        resp.current.effective_n_risk,
        resp.optimized.diversification_ratio,
        resp.optimized.effective_n_risk
    );

    if let Some(ref plan) = resp.executable_plan {
        let _ = writeln!(
            md,
            "\n**Executable Share Trade Sheet ({}, {:?} rounding, rounded_feasible={}):**",
            plan.reporting_currency,
            plan.rounding_mode,
            plan.rounded_feasible.unwrap_or(resp.feasible)
        );
        if !plan.rounding_diagnostics.is_empty() {
            for rd in &plan.rounding_diagnostics {
                let _ = writeln!(md, "- [{}] {}", rd.status, rd.message);
            }
        }
        if !plan.account_funding_checks.is_empty() {
            for chk in &plan.account_funding_checks {
                if !chk.funding_ok {
                    let _ = writeln!(
                        md,
                        "- **Account Funding Shortfall ({}):** {}",
                        chk.account, chk.note
                    );
                }
            }
        }
        if !plan.proxy_mappings.is_empty() {
            for pm in &plan.proxy_mappings {
                let _ = writeln!(md, "- {}", pm.note);
            }
        }
        let _ = writeln!(
            md,
            "Current NAV: {:.2} {} · Total Buy: {:.2} · Total Sell: {:.2} · Est. Costs: {:.2} · Residual Cash: {:.2}",
            plan.current_nav_reporting,
            plan.reporting_currency,
            plan.total_buy_reporting,
            plan.total_sell_reporting,
            plan.estimated_trading_cost_reporting,
            plan.residual_cash_reporting
        );
        if let Some(pv) = plan.post_rounding_vol {
            let _ = writeln!(
                md,
                "Post-rounding vol: {:.2}% · Post-rounding worst stress: {}",
                pv * 100.0,
                plan.post_rounding_worst_stress
                    .map(|s| format!("{:+.2}%", s * 100.0))
                    .unwrap_or_else(|| "n/a".to_string())
            );
        }
        md.push_str("\n| Ticker | Action | Current Sh | Target Sh | Buy/Sell Sh | Trade Amt | Weight | Reason |\n| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |\n");
        for r in plan.rows.iter().take(20) {
            let fmt_sh = |opt: Option<f64>| {
                opt.map(|v| {
                    if (v - v.round()).abs() < 1e-4 {
                        format!("{v:.0}")
                    } else {
                        format!("{v:.4}")
                    }
                })
                .unwrap_or_else(|| "—".to_string())
            };
            let fmt_delta_sh = |opt: Option<f64>| {
                opt.map(|v| {
                    if v.abs() < 1e-6 {
                        "0".to_string()
                    } else if (v - v.round()).abs() < 1e-4 {
                        format!("{v:+.0}")
                    } else {
                        format!("{v:+.4}")
                    }
                })
                .unwrap_or_else(|| "—".to_string())
            };
            let _ = writeln!(
                md,
                "| `{}` | {} | {} | {} | **{}** | {} | {:.1}% -> {:.1}% | {} |",
                r.ticker,
                r.action,
                fmt_sh(r.current_shares),
                fmt_sh(r.target_shares_rounded),
                fmt_delta_sh(r.delta_shares),
                r.trade_amount_reporting
                    .map(|a| format!("{a:+.0} {}", plan.reporting_currency))
                    .unwrap_or_else(|| "—".to_string()),
                r.current_weight * 100.0,
                r.rounded_weight * 100.0,
                r.reason
            );
        }
    } else if !resp.trades.is_empty() {
        md.push_str("\n**Top Rebalance Trades:**\n| Ticker | Action | Current | Optimized | Delta | Risk Share |\n| --- | --- | ---: | ---: | ---: | ---: |\n");
        let ccy = resp.reporting_currency.as_deref().unwrap_or("USD");
        for row in resp.trades.iter().take(15) {
            let notional_str = if let Some(rep) = row.notional_delta_reporting {
                if ccy.eq_ignore_ascii_case("USD") {
                    format!(" ({})", fmt_usd(rep))
                } else {
                    format!(" ({rep:+.2} {ccy})")
                }
            } else if let Some(u) = row.notional_delta_usd {
                format!(" ({})", fmt_usd(u))
            } else {
                String::new()
            };
            let _ = writeln!(
                md,
                "| `{}` | {} | {:.1}% | {:.1}% | {:+.1}%{} | {:.1}% -> {:.1}% |",
                row.ticker,
                row.action,
                row.current_weight * 100.0,
                row.optimized_weight * 100.0,
                row.delta_weight * 100.0,
                notional_str,
                row.current_risk_share * 100.0,
                row.optimized_risk_share * 100.0
            );
        }
    }

    let relaxed: Vec<&nami_core::schemas::OptimizerConstraintDiagnostic> = resp
        .constraint_diagnostics
        .iter()
        .filter(|d| d.status == "relaxed")
        .collect();
    if !relaxed.is_empty() {
        md.push_str("\n**Relaxed Constraints (closest feasible returned):**\n");
        for d in relaxed {
            let _ = writeln!(md, "- {}", d.message);
        }
    }

    if !resp.warnings.is_empty() {
        md.push_str("\n**Notes:**\n");
        for w in &resp.warnings {
            let _ = writeln!(md, "- {w}");
        }
    }

    let _ = writeln!(md, "\n_{}_", resp.disclaimer);
    md
}

async fn tool_optimize_portfolio(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        validate_market_date(d, latest_market_date()).map_err(|e| e.to_string())?;
    }

    let goal = parse_optimization_goal(args)?;
    let book_mode = parse_optimization_book_mode(args)?;
    let candidate_tickers = opt_string_vec(args, "candidate_tickers")?.unwrap_or_default();
    let max_weight = opt_f64(args, "max_weight")?;
    let min_weight = opt_f64(args, "min_weight")?;
    let max_gross_exposure = opt_f64(args, "max_gross_exposure")?;
    let max_turnover = opt_f64(args, "max_turnover")?;
    let min_position_weight = opt_f64(args, "min_position_weight")?.unwrap_or(0.005);
    let transaction_cost_bps = opt_f64(args, "transaction_cost_bps")?.unwrap_or(10.0);
    let risk_aversion = opt_f64(args, "risk_aversion")?;
    let factor_bounds = parse_optimizer_bounds(args, "factor_bounds")?;
    let ticker_bounds = parse_optimizer_bounds(args, "ticker_bounds")?;
    let locked_tickers = opt_string_vec(args, "locked_tickers")?.unwrap_or_default();
    let excluded_tickers = opt_string_vec(args, "excluded_tickers")?.unwrap_or_default();
    let max_stress_loss = opt_f64(args, "max_stress_loss")?;
    let stress_scenario_keys = opt_string_vec(args, "stress_scenario_keys")?.unwrap_or_default();
    let custom_stress_shocks = opt_f64_map(args, "custom_stress_shocks")?;
    let views = parse_optimizer_views(args)?;
    let include_frontier = opt_bool_strict(args, "include_frontier")?.unwrap_or(true);
    let save_as_name = opt_str(args, "save_as_portfolio_name").map(str::to_string);
    let explicit_benchmark = opt_str(args, "benchmark").map(|s| s.to_ascii_uppercase());

    // Validate optional wealth parameters strictly — NEVER silently drop malformed inputs!
    let parsed_hc: Option<nami_core::wealth::HouseholdOptimizerConstraints> =
        match args.get("household_constraints") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'household_constraints': {e}"))?,
            ),
        };
    let parsed_srm: Option<nami_core::wealth::ShareRoundingMode> =
        match args.get("share_rounding_mode") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'share_rounding_mode': {e}"))?,
            ),
        };
    let parsed_tag_filter: Option<nami_core::wealth::TagFilterExpr> = match args.get("tag_filter") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone()).map_err(|e| format!("Invalid 'tag_filter': {e}"))?,
        ),
    };
    let portfolio_ids_opt = opt_string_vec(args, "portfolio_ids")?;
    if portfolio_ids_opt.as_ref().is_some_and(Vec::is_empty) {
        return Err("Parameter 'portfolio_ids' cannot be an empty array.".to_string());
    }
    let portfolio_ids = portfolio_ids_opt.unwrap_or_default();
    let position_ids_opt = opt_string_vec(args, "position_ids")?;
    if position_ids_opt.as_ref().is_some_and(Vec::is_empty) {
        return Err("Parameter 'position_ids' cannot be an empty array.".to_string());
    }
    let position_ids = position_ids_opt.unwrap_or_default();
    let raw_saved_id = opt_str(args, "portfolio_id")
        .or_else(|| opt_str(args, "saved_portfolio_id"))
        .map(|s| s.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX).unwrap_or(s))
        .or_else(|| {
            opt_str(args, "portfolio_key").and_then(|k| k.strip_prefix(SAVED_PORTFOLIO_KEY_PREFIX))
        });
    let raw_group_id = opt_str(args, "group_id")
        .or_else(|| opt_str(args, "portfolio_key").and_then(|k| k.strip_prefix("group:")));
    let raw_dyn_group_id = opt_str(args, "dynamic_group_id");
    let raw_snapshot_id = opt_str(args, "snapshot_id");
    let include_proxies = opt_bool_strict(args, "include_proxies")?.unwrap_or(true);
    let privacy_mode = opt_bool_strict(args, "privacy_mode")?.unwrap_or(false);
    let inline_quantities = opt_f64_map(args, "position_quantities")?;
    if inline_quantities.is_some()
        && (raw_group_id.is_some()
            || raw_dyn_group_id.is_some()
            || raw_saved_id.is_some()
            || !portfolio_ids.is_empty()
            || parsed_tag_filter.is_some()
            || !position_ids.is_empty()
            || raw_snapshot_id.is_some()
            || parsed_hc.is_some()
            || parsed_srm.is_some())
    {
        return Err(
            "Inline 'position_quantities' cannot be combined with saved portfolio/group/tag selectors or household share-rounding constraints; save the positions first or omit conflicting selectors."
                .to_string(),
        );
    }
    let explicit_nav = match opt_f64(args, "portfolio_nav")? {
        Some(raw) => {
            let (v, errs) = validate_nav(raw);
            if !errs.is_empty() {
                return Err(errs.join("; "));
            }
            Some(v)
        }
        None => None,
    };

    // Route directly to the unified wealth optimization service BEFORE any legacy USD mark_book
    // call whenever any saved portfolio, group, multi-asset selector, or household setting is used!
    let use_wealth_opt = inline_quantities.is_none()
        && (raw_group_id.is_some()
            || raw_dyn_group_id.is_some()
            || raw_saved_id.is_some()
            || !portfolio_ids.is_empty()
            || parsed_tag_filter.is_some()
            || !position_ids.is_empty()
            || raw_snapshot_id.is_some()
            || !include_proxies
            || parsed_hc.is_some()
            || parsed_srm.is_some()
            || opt_str(args, "reporting_currency").is_some());

    let resp = if use_wealth_opt {
        let pkey = opt_str(args, "portfolio_key")
            .filter(|k| !k.starts_with(SAVED_PORTFOLIO_KEY_PREFIX) && !k.starts_with("group:"))
            .map(str::to_string);
        let wreq = nami_core::schemas::PortfolioOptimizeRequest {
            portfolio_key: pkey,
            saved_portfolio_id: raw_saved_id.map(str::to_string),
            group_id: raw_group_id.map(str::to_string),
            dynamic_group_id: raw_dyn_group_id.map(str::to_string),
            portfolio_ids,
            tag_filter: parsed_tag_filter,
            position_ids,
            snapshot_id: raw_snapshot_id.map(str::to_string),
            include_proxies: Some(include_proxies),
            privacy_mode: Some(privacy_mode),
            portfolio_name: opt_str(args, "portfolio_name").map(str::to_string),
            portfolio_holdings: opt_f64_map(args, "portfolio_holdings")?,
            benchmark: explicit_benchmark,
            portfolio_nav: explicit_nav,
            reporting_currency: opt_str(args, "reporting_currency").map(str::to_string),
            as_of_date: as_of.map(|d| d.format("%Y-%m-%d").to_string()),
            goal,
            book_mode,
            candidate_tickers,
            max_weight,
            min_weight,
            max_gross_exposure,
            max_turnover,
            min_position_weight,
            transaction_cost_bps,
            risk_aversion,
            factor_bounds,
            ticker_bounds,
            locked_tickers,
            excluded_tickers,
            max_stress_loss,
            stress_scenario_keys,
            custom_stress_shocks,
            views,
            include_frontier,
            household_constraints: parsed_hc,
            share_rounding_mode: parsed_srm,
        };
        crate::wealth_service::run_wealth_optimization_sync(state, &wreq)
            .await
            .map_err(api_error_text)?
    } else {
        let resolved = resolve_mcp_portfolio_full(state, args).await?;
        let mut inherited_nav = resolved.default_nav;
        let portfolio = if let Some(ref qtys) = resolved.quantities {
            let mark_date = as_of.unwrap_or_else(latest_market_date);
            let ccy = resolved.currency.as_deref().unwrap_or("USD");
            let marked = mark_book(qtys, mark_date, ccy, state.deps.market.as_ref())
                .await
                .map_err(|e| api_error_text(map_free_engine_error(e)))?;
            inherited_nav = Some(marked.nav);
            Portfolio::new(
                resolved.portfolio.name.clone(),
                resolved.portfolio.description.clone(),
                marked.weights,
                resolved.benchmark.clone(),
            )
            .map_err(|e| e.to_string())?
        } else {
            resolved.portfolio.clone()
        };
        let portfolio_nav = explicit_nav.or(inherited_nav);
        let req = OptimizePortfolioEngineRequest {
            portfolio,
            portfolio_key: resolved.portfolio_key.clone(),
            benchmark: resolved.benchmark.clone(),
            portfolio_nav,
            as_of_date: as_of,
            goal,
            book_mode,
            candidate_tickers,
            max_weight,
            min_weight,
            max_gross_exposure,
            max_turnover,
            min_position_weight,
            transaction_cost_bps,
            risk_aversion,
            factor_bounds,
            ticker_bounds,
            locked_tickers,
            excluded_tickers,
            max_stress_loss,
            stress_scenario_keys,
            custom_stress_shocks,
            views,
            include_frontier,
        };
        optimize_portfolio(&state.deps, &req, &NoopProgress)
            .await
            .map_err(|e| api_error_text(map_free_engine_error(e)))?
    };

    let mut saved_record: Option<SavedPortfolioRecord> = None;
    if let Some(new_name) = save_as_name {
        let is_trade_ready = resp.trade_ready.unwrap_or(resp.feasible);
        if !is_trade_ready || resp.is_relaxed_illustration.unwrap_or(false) {
            return Err(format!(
                "Cannot save '{}' as a target portfolio because the optimization is not trade-ready ({}).",
                new_name,
                resp.conflicting_constraints
                    .first()
                    .cloned()
                    .unwrap_or_else(|| resp.solver_status.clone())
            ));
        }
        if !resp.optimized.holdings.is_empty() {
            let save_req = SavePortfolioRequest {
                name: new_name,
                description: format!(
                    "Optimized from {} via {} ({}) on {}",
                    resp.portfolio_name,
                    resp.goal.as_str(),
                    resp.book_mode.as_str(),
                    resp.as_of
                ),
                owner_label: None,
                holdings_mode: Some(PortfolioHoldingsMode::Weights),
                holdings: resp.optimized.holdings.clone(),
                position_quantities: None,
                positions: Vec::new(),
                benchmark: resp.benchmark_ticker.clone(),
                default_nav: resp.portfolio_nav,
                reporting_currency: resp
                    .reporting_currency
                    .clone()
                    .or_else(|| Some("USD".to_string())),
                tags: vec![
                    "target-proposal".to_string(),
                    "optimized".to_string(),
                    resp.goal.as_str().to_string(),
                ],
                is_default: false,
                archived: false,
                account: None,
                brokerage: None,
                tax_wrapper: None,
                sort_order: 0,
                portfolio_role: nami_core::wealth::PortfolioRole::TargetProposal,
            };
            let created = create_validated_portfolio(state, save_req, Some(ctx))
                .await
                .map_err(api_error_text)?;
            saved_record = Some(created);
        }
    }

    let md = format_optimize_summary(&resp, saved_record.as_ref());
    let mut structured = serde_json::to_value(&resp).map_err(|e| e.to_string())?;
    if let (Some(obj), Some(ref saved)) = (structured.as_object_mut(), &saved_record) {
        obj.insert(
            "saved_portfolio".to_string(),
            serde_json::to_value(saved).map_err(|e| e.to_string())?,
        );
    }

    Ok(ToolOutcome {
        text: md,
        structured,
    })
}

// ---------------------------------------------------------------------------
// Tool Implementations — Metered LLM Scenarios & Trajectories
// ---------------------------------------------------------------------------

const AUTO_MCP_SCENARIO_PROMPT_EN: &str = "Identify and model the single most likely, highest-impact near-term macro or market risk event facing global markets today based on live market news, VIX, sovereign yields, credit spreads, and FX. Explain why it is the leading current risk and calibrate coherent cross-asset factor shocks.";
const AUTO_MCP_SCENARIO_PROMPT_JA: &str = "最新の市場ニュース、VIX、金利、クレジットスプレッド、為替を踏まえ、足元のグローバル市場で最も起こりやすく影響が大きい短期マクロ・市場リスクをAIが自動特定し、その根拠と首尾一貫したクロスアセットのファクターショックをモデル化してください。";
const AUTO_MCP_HORIZON_PROMPT_EN: &str = "Identify and model the single most likely multi-horizon cross-asset macro trajectory from today's live market regime (yield curves, central-bank policy paths, VIX, FX, and earnings/growth momentum) across each requested horizon checkpoint, calibrating cumulative shocks coherently over time.";
const AUTO_MCP_HORIZON_PROMPT_JA: &str = "足元の金利カーブ、中央銀行の金融政策見通し、VIX、為替、景気・業績モメンタムおよび最新ニュースを踏まえ、今後最も蓋然性の高いマルチホライズンのクロスアセット市場推移をAIが自動構築し、各時点の累積ショックを整合的にモデル化してください。";

fn resolve_mcp_scenario_text(
    args: &Map<String, Value>,
    language: SupportedLanguage,
    is_horizon: bool,
) -> Result<(String, Option<String>), String> {
    if let Some(raw) = opt_str(args, "scenario_text") {
        let len = raw.chars().count();
        if !(MIN_SCENARIO_TEXT_CHARS..=MAX_SCENARIO_TEXT_CHARS).contains(&len) {
            return Err(format!(
                "scenario_text must be between {MIN_SCENARIO_TEXT_CHARS} and {MAX_SCENARIO_TEXT_CHARS} characters."
            ));
        }
        return Ok((raw.to_string(), None));
    }
    if let Some(key) = opt_str(args, "sample_scenario_key") {
        let Some(sample) = sample_scenario_by_key(key) else {
            return Err(format!(
                "Unknown sample_scenario_key '{key}'. Call list_factors_and_samples for valid keys."
            ));
        };
        return Ok((sample.text.to_string(), Some(key.to_string())));
    }
    let prompt = match (is_horizon, language) {
        (false, SupportedLanguage::En) => AUTO_MCP_SCENARIO_PROMPT_EN,
        (false, SupportedLanguage::Ja) => AUTO_MCP_SCENARIO_PROMPT_JA,
        (true, SupportedLanguage::En) => AUTO_MCP_HORIZON_PROMPT_EN,
        (true, SupportedLanguage::Ja) => AUTO_MCP_HORIZON_PROMPT_JA,
    };
    let tag = if is_horizon {
        "mcp_auto_horizon"
    } else {
        "mcp_auto_scenario"
    };
    Ok((prompt.to_string(), Some(tag.to_string())))
}

fn format_scenario_summary(resp: &ScenarioRunResponse) -> String {
    let r: &ScenarioResult = &resp.result;
    let mut md = format!(
        "### Hypothetical Stress Result — {} (as of {})\n",
        r.portfolio_name,
        r.market_date.format("%Y-%m-%d")
    );
    let _ = write!(
        md,
        "**Modeled Portfolio P&L:** {}",
        fmt_pct(r.portfolio_pnl.total_pnl)
    );
    if let Some(nav) = r.portfolio_nav {
        let ccy = r.reporting_currency.as_deref().unwrap_or("USD");
        let pnl_amt = nav * r.portfolio_pnl.total_pnl;
        if ccy.eq_ignore_ascii_case("USD") {
            let _ = write!(md, " ({} on ${nav:.0} NAV)", fmt_usd(pnl_amt));
        } else {
            let _ = write!(md, " ({pnl_amt:+.2} {ccy} on {nav:.2} {ccy} NAV)");
        }
    }
    if let (Some(ref b), Some(active)) = (&r.benchmark_ticker, r.active_return) {
        let _ = write!(md, " · **Active vs {b}:** {}", fmt_pct(active));
    }
    let _ = writeln!(md);

    if let Some(ref ladder) = r.severity_ladder {
        let _ = writeln!(
            md,
            "**Severity ladder:** Worst {} / Base {} / Best {}",
            fmt_pct(ladder.worst_pnl),
            fmt_pct(ladder.base_pnl),
            fmt_pct(ladder.best_pnl)
        );
    }
    if let Some(ref unc) = r.pnl_uncertainty {
        let _ = writeln!(
            md,
            "**Idiosyncratic ±1σ band ({:.1}w):** ±{:.2}%",
            unc.horizon_weeks,
            unc.band_1sigma * 100.0
        );
    }
    if let Some(ref sc) = r.shock_completion {
        let _ = writeln!(
            md,
            "**Plausibility:** {:?} (d={:.2})",
            sc.plausibility_band, sc.mahalanobis_distance
        );
    }
    if let Some(ref ck) = resp.cache_key {
        let _ = writeln!(md, "**cache_key (for `adjust_scenario_shocks`):** `{ck}`");
    }

    let _ = writeln!(md, "\n**Narrative:** {}\n", r.narrative);

    let mut top_factors: Vec<(&String, &f64)> = r
        .portfolio_pnl
        .by_factor_conditional_shapley
        .as_ref()
        .unwrap_or(&r.portfolio_pnl.by_factor_naive)
        .iter()
        .collect();
    top_factors.sort_by(|a, b| {
        b.1.abs()
            .partial_cmp(&a.1.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    if !top_factors.is_empty() {
        let _ = writeln!(md, "**Top factor P&L contributors:**");
        for (f, contrib) in top_factors.iter().take(6) {
            let _ = writeln!(md, "- `{f}`: {}", fmt_pct(**contrib));
        }
    }

    let mut top_tickers: Vec<(&String, &f64)> = r.portfolio_pnl.by_ticker_total.iter().collect();
    top_tickers.sort_by(|a, b| {
        b.1.abs()
            .partial_cmp(&a.1.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    if !top_tickers.is_empty() {
        let _ = writeln!(md, "\n**Top holding impacts:**");
        for (t, contrib) in top_tickers.iter().take(6) {
            let _ = writeln!(md, "- `{t}`: {}", fmt_pct(**contrib));
        }
    }

    if !r.risk_diagnostics.is_empty() {
        let _ = writeln!(
            md,
            "\n**Risk diagnostics ({}):** {}",
            r.risk_diagnostics.len(),
            r.risk_diagnostics
                .iter()
                .take(3)
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    let _ = writeln!(md, "\n_{DISCLAIMER_SHORT}_");
    md
}

fn format_horizon_summary(resp: &HorizonPathResponse) -> String {
    let mut md = format!(
        "### Multi-Horizon Trajectory — {} (as of {}, {})\n",
        resp.portfolio_name,
        resp.as_of,
        resp.weight_mode.as_str()
    );
    let _ = writeln!(
        md,
        "**Trough:** {} at `{}` · **Terminal:** {}",
        fmt_pct(resp.summary.trough_pnl),
        resp.summary.trough_horizon,
        fmt_pct(resp.summary.terminal_pnl)
    );
    if !resp.narrative.is_empty() {
        let _ = writeln!(md, "\n{}\n", resp.narrative);
    }
    let _ = writeln!(
        md,
        "| Horizon | Weeks | Cumulative P&L | Leg P&L | Plausibility |"
    );
    let _ = writeln!(md, "| --- | ---: | ---: | ---: | --- |");
    for cp in &resp.checkpoints {
        let _ = writeln!(
            md,
            "| {} | {:.1} | {} | {} | {:?} |",
            cp.label,
            cp.horizon_weeks,
            fmt_pct(cp.cumulative_pnl),
            fmt_pct(cp.leg_pnl),
            cp.cumulative_plausibility.plausibility_band
        );
    }
    let _ = writeln!(md, "\n_{}_", resp.disclaimer);
    md
}

/// Keep the book's name out of the stored result when the caller, or the owner's default, asks.
fn hide_name_if_private(
    state: &AppState,
    args: &Map<String, Value>,
    portfolio: &mut Portfolio,
) -> Result<bool, String> {
    let requested = opt_bool_strict(args, "privacy_mode")?.unwrap_or(false);
    let private = crate::routes::scenarios::effective_privacy_mode(state, "admin", requested);
    if private {
        portfolio.name = "Private Portfolio".to_string();
        portfolio.description.clear();
    }
    Ok(private)
}

async fn tool_run_stress_scenario(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let execution_mode = match args
        .get("execution_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("metered_ai") | Some("ai_grounded") => {
            nami_core::schemas::ScenarioExecutionMode::MeteredAi
        }
        Some("deterministic_preset") => {
            nami_core::schemas::ScenarioExecutionMode::DeterministicPreset
        }
        Some(other) => {
            return Err(format!(
                "Invalid execution_mode '{other}'; expected 'metered_ai' or 'deterministic_preset'."
            ));
        }
    };
    if execution_mode != nami_core::schemas::ScenarioExecutionMode::DeterministicPreset {
        state.check_llm_limit(ctx).map_err(api_error_text)?;
    }
    let language = parse_language(args)?;
    let sample_key_opt = args
        .get("sample_scenario_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (scenario_text, sample_tag) = if execution_mode
        == nami_core::schemas::ScenarioExecutionMode::DeterministicPreset
    {
        let key = sample_key_opt.as_deref().ok_or_else(|| {
            "Deterministic preset replay ($0 / no AI) requires sample_scenario_key.".to_string()
        })?;
        let sample = sample_scenario_by_key(key).ok_or_else(|| {
            format!("Unknown deterministic preset '{key}'. Choose a curated sample_scenario_key.")
        })?;
        (sample.text.to_string(), Some(sample.key.to_string()))
    } else {
        resolve_mcp_scenario_text(args, language, false)?
    };
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        if d > latest_market_date() {
            return Err("as_of_date cannot be after the latest NYSE close.".to_string());
        }
    }
    let mut resolved = resolve_mcp_portfolio_full(state, args).await?;
    let privacy_mode = hide_name_if_private(state, args, &mut resolved.portfolio)?;

    let nav = if resolved.quantities.is_some() {
        None
    } else {
        match opt_f64(args, "portfolio_nav")?.or(resolved.default_nav) {
            Some(raw) => {
                let (valid_nav, errs) = validate_nav(raw);
                if !errs.is_empty() {
                    return Err(errs.join("; "));
                }
                Some(valid_nav)
            }
            None => None,
        }
    };
    let currency = if resolved.quantities.is_some() || nav.is_some() {
        resolved
            .currency
            .clone()
            .or_else(|| Some("USD".to_string()))
    } else {
        None
    };

    ctx.tag_run_dimensions(
        Some(sample_tag.as_deref().unwrap_or("mcp_custom")),
        Some(resolved.portfolio_key.as_str()),
    );

    let (result, cache_key) =
        if execution_mode == nami_core::schemas::ScenarioExecutionMode::DeterministicPreset {
            let preset_key = sample_key_opt.as_deref().expect("validated preset key");
            let flight_key = nami_llm::compute_deterministic_preset_cache_key(
                preset_key,
                &resolved.portfolio_key,
                &resolved.portfolio.holdings,
                &state.config,
                as_of,
                resolved.quantities.as_ref(),
                language,
            )
            .map_err(|e| api_error_text(map_run_error(e)))?;
            let preset_req = nami_llm::RunDeterministicPresetRequest {
                sample_scenario_key: preset_key.to_string(),
                portfolio: resolved.portfolio.clone(),
                portfolio_key: resolved.portfolio_key.clone(),
                market_date: as_of,
                position_quantities: resolved.quantities.clone(),
                portfolio_nav: nav,
                reporting_currency: currency,
                benchmark: resolved.benchmark.clone(),
                language,
                skip_cache: false,
            };
            let result = {
                let _guard = state.deps.single_flight.acquire(&flight_key).await;
                nami_llm::run_deterministic_preset_scenario(&state.deps, &preset_req, &NoopProgress)
                    .await
                    .map_err(|e| api_error_text(map_run_error(e)))?
            };
            let cache_key = if as_of == Some(result.market_date) {
                flight_key
            } else {
                nami_llm::compute_deterministic_preset_cache_key(
                    preset_key,
                    &resolved.portfolio_key,
                    &resolved.portfolio.holdings,
                    &state.config,
                    Some(result.market_date),
                    resolved.quantities.as_ref(),
                    language,
                )
                .map_err(|e| api_error_text(map_run_error(e)))?
            };
            (result, cache_key)
        } else {
            let (model, _telemetry) = state.metered_gemini().await.map_err(api_error_text)?;

            let flight_key = compute_scenario_cache_key(
                &scenario_text,
                &resolved.portfolio_key,
                &resolved.portfolio.holdings,
                &state.config,
                as_of,
                resolved.quantities.as_ref(),
                None,
                language,
            )
            .map_err(|e| api_error_text(map_run_error(e)))?;

            let run_req = RunScenarioRequest {
                scenario_text: scenario_text.clone(),
                portfolio: resolved.portfolio.clone(),
                portfolio_key: resolved.portfolio_key.clone(),
                market_date: as_of,
                position_quantities: resolved.quantities.clone(),
                portfolio_nav: nav,
                reporting_currency: currency,
                benchmark: resolved.benchmark.clone(),
                pinned_event_ids: None,
                language,
                skip_cache: false,
            };

            let result = {
                let _guard = state.deps.single_flight.acquire(&flight_key).await;
                run_scenario(&state.deps, &model, &run_req, &NoopProgress)
                    .await
                    .map_err(|e| api_error_text(map_run_error(e)))?
            };

            let cache_key = if as_of == Some(result.market_date) {
                flight_key
            } else {
                compute_scenario_cache_key(
                    &scenario_text,
                    &resolved.portfolio_key,
                    &resolved.portfolio.holdings,
                    &state.config,
                    Some(result.market_date),
                    resolved.quantities.as_ref(),
                    None,
                    language,
                )
                .map_err(|e| api_error_text(map_run_error(e)))?
            };
            (result, cache_key)
        };

    let mut reproducibility = build_reproducibility(
        &state.config,
        &result,
        &resolved.portfolio_key,
        result.requested_as_of_date.unwrap_or(result.market_date),
        result.market_date,
    )
    .map_err(|e| api_error_text(map_run_error(e)))?;
    reproducibility.privacy_mode = privacy_mode;

    let analog_events = cached_analog_events()
        .map_err(|e| api_error_text(map_run_error(e)))?
        .clone();

    let resp = ScenarioRunResponse {
        result,
        analog_events,
        cache_key: Some(cache_key),
        reproducibility: Some(reproducibility),
    };

    let md = format_scenario_summary(&resp);
    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "cache_key": resp.cache_key,
            "result": resp.result,
            "reproducibility": resp.reproducibility,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_adjust_scenario_shocks(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let cache_key = req_str(args, "cache_key")?;
    let raw_overrides = opt_f64_map(args, "overrides")?;
    let adjustment_text = opt_str(args, "adjustment_text").map(str::to_string);
    if raw_overrides.is_some() == adjustment_text.is_some() {
        return Err("Provide exactly one of 'overrides' or 'adjustment_text'.".to_string());
    }
    let benchmark = opt_str(args, "benchmark").map(|s| s.to_ascii_uppercase());

    // Merge partial MCP overrides onto the cached canonical factor map so callers
    // can tweak a single factor (e.g. `{"SPY": -0.20}`) without repeating every
    // unchanged factor; unknown keys still pass through for canonical validation.
    let overrides = match raw_overrides {
        Some(partial) => {
            if partial.is_empty() {
                return Err("Provide at least one factor override in 'overrides'.".to_string());
            }
            let use_hot = state.deps.scenario_cache.uses_hot_lru();
            let mut cached_opt = if use_hot {
                state.deps.warm_cache.get_hot_scenario(&cache_key)
            } else {
                None
            };
            if cached_opt.is_none() {
                let ttl_hours = 24 * state.deps.config.llm_cache_ttl_days;
                match state
                    .deps
                    .scenario_cache
                    .get_json(&cache_key, ttl_hours)
                    .await
                {
                    Ok(hit) => cached_opt = hit,
                    Err(err) => {
                        return Err(api_error_text(map_adjust_error(
                            nami_core::errors::NamiError::ScenarioCacheUnavailable(format!(
                                "Scenario cache unavailable: {err}"
                            )),
                        )));
                    }
                }
            }
            let Some(cached_val) = cached_opt else {
                return Err(api_error_text(map_adjust_error(
                    nami_core::errors::NamiError::Expired(
                        "Scenario cache entry has expired; please re-run the scenario.".to_string(),
                    ),
                )));
            };
            let canonical: ScenarioResult = serde_json::from_value(cached_val)
                .map_err(|e| format!("Cached scenario payload could not be decoded: {e}"))?;
            let mut merged: IndexMap<String, f64> = canonical
                .factor_shocks
                .iter()
                .map(|fs| (fs.factor.clone(), fs.shock))
                .collect();
            for (k, v) in partial {
                if let Some(existing_key) = merged
                    .keys()
                    .find(|ek| ek.eq_ignore_ascii_case(&k))
                    .cloned()
                {
                    merged.insert(existing_key, v);
                } else {
                    merged.insert(k, v);
                }
            }
            Some(merged)
        }
        None => None,
    };

    // Manual numeric overrides (`overrides` without `adjustment_text`) are strictly $0
    // deterministic recalculations — enforce via ZeroCallGuardTransport so exhausted daily
    // AI quota never blocks manual factor tweaks.
    let model = if overrides.is_some() && adjustment_text.is_none() {
        nami_llm::GeminiService::new(
            Arc::new(nami_core::traits::ZeroCallGuardTransport),
            &state.config,
        )
    } else {
        let (metered, _telemetry) = state.metered_gemini().await.map_err(api_error_text)?;
        metered
    };
    let adj_req = AdjustScenarioRequest {
        cache_key: cache_key.clone(),
        overrides,
        adjustment_text,
        benchmark,
    };
    let result = adjust_scenario_shocks(&state.deps, &model, &adj_req)
        .await
        .map_err(|e| api_error_text(map_adjust_error(e)))?;

    let analog_events = cached_analog_events()
        .map_err(|e| api_error_text(map_adjust_error(e)))?
        .clone();
    let resp = ScenarioRunResponse {
        result,
        analog_events,
        cache_key: Some(cache_key),
        reproducibility: None,
    };

    let md = format_scenario_summary(&resp);
    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "cache_key": resp.cache_key,
            "result": resp.result,
            "disclaimer": DISCLAIMER_SHORT,
        }),
    })
}

async fn tool_run_horizon_scenario(
    state: &AppState,
    ctx: &RequestContext,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    state.check_llm_limit(ctx).map_err(api_error_text)?;
    let language = parse_language(args)?;
    let (scenario_text, sample_tag) = resolve_mcp_scenario_text(args, language, true)?;
    let as_of = opt_date(args, "as_of_date")?;
    if let Some(d) = as_of {
        if d > latest_market_date() {
            return Err("as_of_date cannot be after the latest NYSE close.".to_string());
        }
    }
    let weight_mode = parse_weight_mode(args)?;
    let (mut portfolio, portfolio_key) =
        resolve_mcp_portfolio_as_weights(state, args, as_of).await?;
    hide_name_if_private(state, args, &mut portfolio)?;
    let benchmark = opt_str(args, "benchmark")
        .map(|s| s.to_ascii_uppercase())
        .or_else(|| portfolio.benchmark.clone());

    let horizons: Vec<(String, f64)> = match args.get("horizons") {
        None | Some(Value::Null) => default_tactical_horizons(),
        Some(Value::Array(arr)) if arr.is_empty() => default_tactical_horizons(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Each horizon slot needs a non-empty 'label'.".to_string())?;
                let weeks = item
                    .get("horizon_weeks")
                    .and_then(Value::as_f64)
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .ok_or_else(|| {
                        "Each horizon slot needs a positive finite 'horizon_weeks'.".to_string()
                    })?;
                out.push((label.to_string(), weeks));
            }
            out
        }
        Some(_) => return Err("Parameter 'horizons' must be an array.".to_string()),
    };

    ctx.tag_run_dimensions(
        Some(sample_tag.as_deref().unwrap_or("mcp_horizon")),
        Some(portfolio_key.as_str()),
    );

    let (model, _telemetry) = state.metered_gemini().await.map_err(api_error_text)?;
    let req = RunHorizonScenarioRequest {
        scenario_text,
        horizons,
        weight_mode,
        portfolio,
        portfolio_key,
        market_date: as_of,
        benchmark,
        language,
        skip_cache: false,
    };

    let resp = run_horizon_scenario(&state.deps, &model, &req, &NoopProgress)
        .await
        .map_err(|e| api_error_text(map_run_error(e)))?;

    let md = format_horizon_summary(&resp);
    Ok(ToolOutcome {
        text: md,
        structured: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
    })
}

// ---------------------------------------------------------------------------
// Tool Implementations — Discovery, Saved Scenarios, Search & Fetch
// ---------------------------------------------------------------------------

fn tool_list_factors_and_samples(args: &Map<String, Value>) -> Result<ToolOutcome, String> {
    const CANONICAL_GROUPS: &[&str] = &["market", "sector", "style", "macro"];
    const SUBGROUP_ALIASES: &[(&str, &[&str])] = &[
        ("fx", &["DXY", "USDJPY"]),
        ("rates", &["TNX", "SHY"]),
        ("credit", &["HYG"]),
        ("commodity", &["OIL", "GLD"]),
        ("volatility", &["VIX"]),
    ];
    let valid_groups: Vec<&str> = CANONICAL_GROUPS
        .iter()
        .copied()
        .chain(SUBGROUP_ALIASES.iter().map(|(k, _)| *k))
        .collect();

    let group_filter = opt_str(args, "group").map(|g| g.trim().to_ascii_lowercase());
    let mut factors = factor_metadata();
    let mut resolved_alias: Option<&str> = None;
    if let Some(ref g) = group_filter {
        if CANONICAL_GROUPS.contains(&g.as_str()) {
            factors.retain(|f| f.group.eq_ignore_ascii_case(g));
        } else if let Some((_, keys)) = SUBGROUP_ALIASES.iter().find(|(k, _)| *k == g.as_str()) {
            resolved_alias = Some(g.as_str());
            factors.retain(|f| keys.iter().any(|k| f.key.eq_ignore_ascii_case(k)));
        } else {
            return Err(format!(
                "Unsupported factor group '{}'. Supported canonical groups: {}; macro sub-group aliases: {}.",
                g,
                CANONICAL_GROUPS.join(", "),
                SUBGROUP_ALIASES
                    .iter()
                    .map(|(k, _)| *k)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    let scenarios: Vec<Value> = SAMPLE_SCENARIOS
        .iter()
        .map(|s| {
            json!({
                "key": s.key,
                "name": s.name,
                "text": s.text,
            })
        })
        .collect();

    let events = cached_analog_events().map_err(|e| e.to_string())?;
    let event_list: Vec<Value> = events
        .values()
        .map(|ev| {
            json!({
                "event_id": ev.event_id,
                "name": ev.name,
                "start_date": ev.start_date,
                "end_date": ev.end_date,
                "tags": ev.tags,
            })
        })
        .collect();

    let mut md = format!("### Factor Universe ({} factors)\n", factors.len());
    for f in &factors {
        let _ = writeln!(
            md,
            "- `{}` ({}, {}): {} — {}",
            f.key,
            f.group,
            f.unit.as_str(),
            f.display_name,
            f.description
        );
    }
    let _ = writeln!(md, "\n### Sample Scenarios ({})", scenarios.len());
    for s in SAMPLE_SCENARIOS {
        let _ = writeln!(md, "- `{}` — **{}**", s.key, s.name);
    }
    let _ = writeln!(
        md,
        "\n### Historical Analog Events: {} episodes",
        event_list.len()
    );

    Ok(ToolOutcome {
        text: md,
        structured: json!({
            "factors": factors,
            "valid_groups": valid_groups,
            "canonical_groups": CANONICAL_GROUPS,
            "resolved_alias": resolved_alias,
            "sample_scenarios": scenarios,
            "historical_events": event_list,
        }),
    })
}

async fn tool_list_saved_scenarios(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let tag = opt_str(args, "tag");
    let limit = opt_usize(args, "limit")?.unwrap_or(20).clamp(1, 100);

    let items = state
        .store
        .list_scenarios(tag, limit)
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?;

    let mut md = format!("### Saved Scenarios ({})\n", items.len());
    if items.is_empty() {
        let _ = writeln!(md, "No saved scenarios found.");
    } else {
        for item in &items {
            let _ = writeln!(
                md,
                "- **{}** (`{}`) — {} · P&L {} · as of {}",
                item.name,
                item.id,
                item.portfolio_name,
                fmt_pct(item.total_pnl),
                item.effective_as_of_date.format("%Y-%m-%d")
            );
        }
    }

    Ok(ToolOutcome {
        text: md,
        structured: json!({ "scenarios": items }),
    })
}

async fn tool_get_saved_scenario(
    state: &AppState,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let id = req_str(args, "scenario_id")?;
    let rec = state
        .store
        .get_scenario(&id)
        .await
        .map_err(|e| api_error_text(map_store_error(e)))?
        .ok_or_else(|| format!("Saved scenario '{id}' not found."))?;

    let md = format!(
        "### Saved Scenario — {} (`{}`)\nPortfolio: **{}** (`{}`) · Market date: {} · Modeled P&L: **{}**\n\n**Narrative:** {}\n\n_{DISCLAIMER_SHORT}_",
        rec.name,
        rec.id,
        rec.portfolio_name,
        rec.portfolio_key,
        rec.result.market_date.format("%Y-%m-%d"),
        fmt_pct(rec.result.portfolio_pnl.total_pnl),
        rec.result.narrative
    );

    Ok(ToolOutcome {
        text: md,
        structured: json!({ "scenario": rec }),
    })
}

fn matches_query(haystack: &str, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let lower = haystack.to_ascii_lowercase();
    tokens.iter().all(|tok| lower.contains(tok))
}

async fn tool_search(
    state: &AppState,
    origin: &str,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let query = opt_str(args, "query").unwrap_or("");
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut results: Vec<Value> = Vec::new();
    let mut unavailable: Vec<&str> = Vec::new();

    // 1. Saved admin portfolios
    let saved = state.store.list_portfolios().await;
    if saved.is_err() {
        unavailable.push("saved portfolios");
    }
    if let Ok(saved) = saved {
        for p in saved {
            let positions = nami_core::wealth::effective_positions_for_portfolio(&p);
            let mut tickers: Vec<&str> = positions
                .iter()
                .map(|pos| {
                    if pos.ticker.trim().is_empty() {
                        pos.instrument_name.as_str()
                    } else {
                        pos.ticker.as_str()
                    }
                })
                .collect();
            tickers.dedup();
            let hay = format!(
                "{} {} {} {} {}",
                p.name,
                p.description,
                p.tags.join(" "),
                p.benchmark.as_deref().unwrap_or(""),
                tickers.join(" ")
            );
            if matches_query(&hay, &tokens) {
                results.push(json!({
                    "id": format!("portfolio:{}", p.id),
                    "title": format!("Saved Portfolio: {}", p.name),
                    "text": format!(
                        "{} mode · {} positions ({}) · {}",
                        p.holdings_mode.as_str(),
                        tickers.len(),
                        tickers.iter().take(8).copied().collect::<Vec<_>>().join(", "),
                        p.description
                    ),
                    "url": format!("{origin}/#portfolio={}", p.id),
                }));
            }
        }
    }

    let groups = state.store.list_groups().await;
    if groups.is_err() {
        unavailable.push("portfolio groups");
    }
    for g in groups.unwrap_or_default() {
        if matches_query(&format!("{} {} group", g.name, g.description), &tokens) {
            results.push(json!({
                "id": format!("group:{}", g.id),
                "title": format!("Portfolio Group: {}", g.name),
                "text": g.description,
                "url": format!("{origin}/#group={}", g.id),
            }));
        }
    }

    // 2. Saved scenarios
    let scenarios = state.store.list_scenarios(None, 50).await;
    if scenarios.is_err() {
        unavailable.push("saved scenarios");
    }
    if let Ok(scenarios) = scenarios {
        for s in scenarios {
            let hay = format!("{} {} {}", s.name, s.portfolio_name, s.tags.join(" "));
            if matches_query(&hay, &tokens) {
                results.push(json!({
                    "id": format!("saved_scenario:{}", s.id),
                    "title": format!("Saved Scenario: {}", s.name),
                    "text": format!(
                        "Portfolio: {} · P&L {} · as of {}",
                        s.portfolio_name,
                        fmt_pct(s.total_pnl),
                        s.effective_as_of_date.format("%Y-%m-%d")
                    ),
                    "url": format!("{origin}/#scenario={}", s.id),
                }));
            }
        }
    }

    // 3. Curated sample portfolios
    if let Ok(samples) = sample_portfolios() {
        for (key, p) in samples {
            let tickers: Vec<&str> = p.holdings.keys().map(String::as_str).collect();
            let hay = format!("{} {} {} {}", key, p.name, p.description, tickers.join(" "));
            if matches_query(&hay, &tokens) {
                results.push(json!({
                    "id": format!("sample_portfolio:{key}"),
                    "title": format!("Sample Portfolio: {}", p.name),
                    "text": format!("{} ({} holdings)", p.description, p.holdings.len()),
                    "url": format!("{origin}/#sample-portfolio={key}"),
                }));
            }
        }
    }

    // 4. Sample scenarios
    for s in SAMPLE_SCENARIOS {
        let hay = format!("{} {} {}", s.key, s.name, s.text);
        if matches_query(&hay, &tokens) {
            results.push(json!({
                "id": format!("sample_scenario:{}", s.key),
                "title": format!("Sample Scenario: {}", s.name),
                "text": s.text,
                "url": format!("{origin}/#sample-scenario={}", s.key),
            }));
        }
    }

    // 5. Historical analog events
    if let Ok(events) = cached_analog_events() {
        for ev in events.values() {
            let hay = format!(
                "{} {} {} {}",
                ev.event_id,
                ev.name,
                ev.tags.join(" "),
                ev.description
            );
            if matches_query(&hay, &tokens) {
                results.push(json!({
                    "id": format!("event:{}", ev.event_id),
                    "title": format!("Historical Event: {}", ev.name),
                    "text": format!(
                        "{} to {} · {} — {}",
                        ev.start_date,
                        ev.end_date,
                        ev.tags.join(", "),
                        ev.description
                    ),
                    "url": format!("{origin}/#event={}", ev.event_id),
                }));
            }
        }
    }

    let total_matches = results.len();
    results.truncate(20);
    let mut payload = json!({ "results": results, "total_matches": total_matches });
    if !unavailable.is_empty() {
        payload["warning"] = json!(format!(
            "Storage could not be read, so these are missing from the results: {}.",
            unavailable.join(", ")
        ));
    }
    let text = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    Ok(ToolOutcome {
        text,
        structured: payload,
    })
}

async fn tool_fetch(
    state: &AppState,
    origin: &str,
    args: &Map<String, Value>,
) -> Result<ToolOutcome, String> {
    let raw_id = req_str(args, "id")?;
    let (prefix, key) = raw_id.split_once(':').ok_or_else(|| {
        "Invalid id format. Expected '<kind>:<id>' returned by `search` (e.g. 'portfolio:<id>')."
            .to_string()
    })?;

    let payload = match prefix {
        "portfolio" => {
            let rec = state
                .store
                .get_portfolio(key)
                .await
                .map_err(|e| api_error_text(map_store_error(e)))?
                .ok_or_else(|| format!("Saved portfolio '{key}' not found."))?;
            let snaps = state
                .store
                .list_snapshots(key)
                .await
                .map_err(|e| api_error_text(map_store_error(e)))?;
            let body = serde_json::to_string_pretty(&json!({
                "portfolio": rec,
                "snapshots": marked_snapshots(&snaps).map_err(|e| e.to_string())?,
            }))
            .map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Saved Portfolio: {}", rec.name),
                "text": body,
                "url": format!("{origin}/#portfolio={key}"),
                "metadata": {
                    "kind": "portfolio",
                    "holdings_mode": rec.holdings_mode,
                    "is_default": rec.is_default,
                },
            })
        }
        "group" => {
            let group = state
                .store
                .get_group(key)
                .await
                .map_err(|e| api_error_text(map_store_error(e)))?
                .ok_or_else(|| format!("Portfolio group '{key}' not found."))?;
            let snapshots = state
                .store
                .list_group_snapshots(key)
                .await
                .map_err(|e| api_error_text(map_store_error(e)))?;
            let body = serde_json::to_string_pretty(&json!({
                "group": group,
                "snapshots": snapshots,
            }))
            .map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Portfolio Group: {}", group.name),
                "text": body,
                "url": format!("{origin}/#group={key}"),
                "metadata": { "kind": "group" },
            })
        }
        "sample_portfolio" => {
            let samples = sample_portfolios().map_err(|e| e.to_string())?;
            let p = samples
                .get(key)
                .ok_or_else(|| format!("Sample portfolio '{key}' not found."))?;
            let body = serde_json::to_string_pretty(&json!({
                "key": key,
                "name": p.name,
                "description": p.description,
                "benchmark": p.benchmark,
                "holdings": p.holdings,
            }))
            .map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Sample Portfolio: {}", p.name),
                "text": body,
                "url": format!("{origin}/#sample-portfolio={key}"),
                "metadata": { "kind": "sample_portfolio" },
            })
        }
        "saved_scenario" => {
            let rec = state
                .store
                .get_scenario(key)
                .await
                .map_err(|e| api_error_text(map_store_error(e)))?
                .ok_or_else(|| format!("Saved scenario '{key}' not found."))?;
            let body = serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Saved Scenario: {}", rec.name),
                "text": body,
                "url": format!("{origin}/#scenario={key}"),
                "metadata": {
                    "kind": "saved_scenario",
                    "portfolio_name": rec.portfolio_name,
                    "total_pnl": rec.result.portfolio_pnl.total_pnl,
                },
            })
        }
        "sample_scenario" => {
            let s = sample_scenario_by_key(key)
                .ok_or_else(|| format!("Sample scenario '{key}' not found."))?;
            let body = serde_json::to_string_pretty(&json!({
                "key": s.key,
                "name": s.name,
                "text": s.text,
                "fallback_events": scenario_fallback_events(s.key),
            }))
            .map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Sample Scenario: {}", s.name),
                "text": body,
                "url": format!("{origin}/#sample-scenario={key}"),
                "metadata": { "kind": "sample_scenario" },
            })
        }
        "event" => {
            let events = cached_analog_events().map_err(|e| e.to_string())?;
            let ev = events
                .get(key)
                .ok_or_else(|| format!("Historical event '{key}' not found."))?;
            let body = serde_json::to_string_pretty(ev).map_err(|e| e.to_string())?;
            json!({
                "id": raw_id,
                "title": format!("Historical Event: {}", ev.name),
                "text": body,
                "url": format!("{origin}/#event={key}"),
                "metadata": {
                    "kind": "event",
                    "start_date": ev.start_date,
                    "end_date": ev.end_date,
                    "tags": ev.tags,
                },
            })
        }
        other => {
            return Err(format!("Unsupported fetch prefix '{other}'."));
        }
    };

    let text = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    Ok(ToolOutcome {
        text,
        structured: payload,
    })
}

// ---------------------------------------------------------------------------
// MCP Resources & Prompts
// ---------------------------------------------------------------------------

fn static_resource_definitions() -> Vec<Value> {
    let resources = vec![
        json!({
            "uri": "nami://portfolios",
            "name": "Portfolios",
            "title": "Saved Admin & Sample Portfolios",
            "description": "All saved admin portfolios and curated sample books.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://factors",
            "name": "Factors",
            "title": "28-Factor Risk Universe",
            "description": "Complete 28-factor metadata including groups and native return/yield units.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://scenarios/samples",
            "name": "Sample Scenarios",
            "title": "9 Curated Macro Stress Scenarios",
            "description": "Curated stress scenario prompts and keys.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": "nami://methodology",
            "name": "Methodology",
            "title": "nami Quantitative Methodology & Framing",
            "description": "Overview of nami's tiered orthogonal ridge factor model, Conditional Shapley attribution, and educational disclaimer.",
            "mimeType": "text/markdown",
        }),
    ];
    let mut all = resources;
    all.extend(crate::mcp_wealth::wealth_static_resources());
    all
}

pub(crate) fn static_resource_definitions_for(
    personal_wealth_enabled: bool,
    interactive_analysis_enabled: bool,
    origin: &str,
) -> Vec<Value> {
    let mut all = static_resource_definitions();
    all.extend(
        crate::mcp_personal_wealth::personal_wealth_static_resources(personal_wealth_enabled),
    );
    if interactive_analysis_enabled {
        all.push(crate::mcp_analysis::ui_resource_descriptor(origin));
    }
    all
}

fn resource_templates() -> Vec<Value> {
    vec![
        json!({
            "uriTemplate": "nami://portfolios/{portfolio_id}",
            "name": "Saved Portfolio by ID",
            "description": "Holdings, metadata, and dated snapshots for a specific saved admin portfolio.",
            "mimeType": "application/json",
        }),
        json!({
            "uriTemplate": "nami://groups/{group_id}",
            "name": "Portfolio Group by ID",
            "description": "Configuration, member references, and snapshots for a specific portfolio group.",
            "mimeType": "application/json",
        }),
    ]
}

async fn handle_resources_read(
    state: &AppState,
    caller: &McpCaller,
    origin: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "Missing resource 'uri'.".to_string(),
        ));
    };

    if uri == crate::mcp_analysis::MCP_APP_CHART_URI {
        if !state.config.interactive_analysis_enabled {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Interactive portfolio analysis UI resource is disabled.".to_string(),
            ));
        }
        return Ok(crate::mcp_analysis::ui_resource_read_response(origin));
    }

    if uri == "nami://portfolios" {
        if !caller.has_scope(nami_core::security::SCOPE_PORTFOLIO_READ) {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Insufficient OAuth scope: reading 'nami://portfolios' requires 'portfolio:read'."
                    .to_string(),
            ));
        }
        let saved = state
            .store
            .list_portfolios()
            .await
            .map_err(|e| (JSONRPC_INTERNAL_ERROR, api_error_text(map_store_error(e))))?;
        let samples = sample_portfolios().map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        let text = serde_json::to_string_pretty(&json!({
            "saved_portfolios": saved,
            "sample_portfolios": samples,
        }))
        .map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }]
        }));
    }

    if let Some(pid) = uri.strip_prefix("nami://portfolios/") {
        if !caller.has_scope(nami_core::security::SCOPE_PORTFOLIO_READ) {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Insufficient OAuth scope: reading portfolio resources requires 'portfolio:read'."
                    .to_string(),
            ));
        }
        let rec = state
            .store
            .get_portfolio(pid)
            .await
            .map_err(|e| (JSONRPC_INTERNAL_ERROR, api_error_text(map_store_error(e))))?
            .ok_or_else(|| {
                (
                    MCP_RESOURCE_NOT_FOUND,
                    format!("Portfolio resource '{uri}' not found."),
                )
            })?;
        let snapshots = state
            .store
            .list_snapshots(pid)
            .await
            .map_err(|e| (JSONRPC_INTERNAL_ERROR, api_error_text(map_store_error(e))))?;
        let marked =
            marked_snapshots(&snapshots).map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        let text = serde_json::to_string_pretty(&json!({
            "portfolio": rec,
            "snapshots": marked,
        }))
        .map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }]
        }));
    }

    if uri == "nami://factors" {
        let text = serde_json::to_string_pretty(&factor_metadata())
            .map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }]
        }));
    }

    if uri == "nami://scenarios/samples" {
        let text = serde_json::to_string_pretty(SAMPLE_SCENARIOS)
            .map_err(|e| (JSONRPC_INTERNAL_ERROR, e.to_string()))?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }]
        }));
    }

    if uri == "nami://methodology" {
        let text = format!(
            "# nami Quantitative Methodology\n\n\
             - **Factor model:** 28-factor tiered market-orthogonal ridge regression (`ridge-rel-v4`) over weekly returns with native units (simple returns for equities/credit/commodities/FX, decimal yield changes for rates, log-return for VIX).\n\
             - **Shock completion & plausibility:** Ledoit-Wolf shrinkage covariance across the 28-factor universe with Student-t5 multivariate tail plausibility and leave-one-out tension diagnostics.\n\
             - **Attribution:** Antithetic Ledoit-Wolf Conditional Shapley attribution (explicit & grouped).\n\
             - **Multi-horizon trajectories (1W-3Y):** Compounded buy-and-hold or rebalanced paths with limited-liability floors and rolling-window empirical envelopes.\n\
             - **Disclaimer:** {DISCLAIMER_SHORT}\n"
        );
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": text,
            }]
        }));
    }

    if (uri.starts_with("nami://groups")
        || uri == "nami://tags"
        || uri == "nami://instruments"
        || uri == "nami://optimizations"
        || uri == "nami://household/balance-sheet")
        && !caller.has_scope(nami_core::security::SCOPE_PORTFOLIO_READ)
    {
        return Err((
            JSONRPC_INVALID_PARAMS,
            format!("Insufficient OAuth scope: reading '{uri}' requires 'portfolio:read'."),
        ));
    }
    if let Some(res) = crate::mcp_wealth::read_wealth_resource(state, uri).await {
        return res;
    }

    if let Some(res) =
        crate::mcp_personal_wealth::read_personal_wealth_resource(state, caller, uri).await
    {
        return res;
    }

    Err((
        MCP_RESOURCE_NOT_FOUND,
        format!("Unknown resource URI: {uri}"),
    ))
}

fn prompt_definitions() -> Vec<Value> {
    let mut prompts = vec![
        json!({
            "name": "stress_test_portfolio",
            "title": "Stress Test a Portfolio",
            "description": "Guided workflow to load a saved portfolio, inspect its factor profile, and run a hypothetical macro stress scenario.",
            "arguments": [
                {
                    "name": "portfolio",
                    "description": "Optional saved portfolio name or ID (defaults to user's default saved portfolio).",
                    "required": false,
                },
                {
                    "name": "scenario",
                    "description": "Natural-language description of the macro stress event to test.",
                    "required": false,
                }
            ]
        }),
        json!({
            "name": "portfolio_risk_review",
            "title": "Comprehensive Portfolio Risk Review",
            "description": "Zero-LLM risk audit combining factor exposures, 9-scenario stress pack, and worst historical crisis replays.",
            "arguments": [
                {
                    "name": "portfolio",
                    "description": "Optional saved portfolio name or ID.",
                    "required": false,
                }
            ]
        }),
        json!({
            "name": "optimize_and_hedge_portfolio",
            "title": "Optimize & Stress-Hedge a Portfolio",
            "description": "Guided workflow to profile a portfolio, optimize it for risk/stress resilience with optional hedge sleeves and turnover guardrails, and review the trade sheet.",
            "arguments": [
                {
                    "name": "portfolio",
                    "description": "Optional saved portfolio name or ID (defaults to user's default saved portfolio).",
                    "required": false,
                },
                {
                    "name": "goal",
                    "description": "Optimization goal (e.g. 'stress_hardened', 'risk_parity', 'min_volatility', 'factor_target', 'max_sharpe', 'track_benchmark').",
                    "required": false,
                }
            ]
        }),
    ];
    prompts.extend(crate::mcp_wealth::wealth_prompt_definitions());
    prompts
}

fn prompt_definitions_for_flags(
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
) -> Vec<Value> {
    let mut prompts = prompt_definitions();
    prompts.extend(
        crate::mcp_predictive_stress::predictive_stress_prompt_definitions(
            predictive_stress_enabled,
        ),
    );
    prompts.extend(
        crate::mcp_personal_wealth::personal_wealth_prompt_definitions(personal_wealth_enabled),
    );
    prompts
}

fn handle_prompts_get_for_flags(
    predictive_stress_enabled: bool,
    personal_wealth_enabled: bool,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((JSONRPC_INVALID_PARAMS, "Missing prompt 'name'.".to_string()));
    };
    let args = params
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let portfolio_hint = args
        .get("portfolio")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match name {
        "stress_test_portfolio" => {
            let scenario_hint = args
                .get("scenario")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("the stress scenario described by the user (or omit scenario_text to let AI autonomously select today's most likely near-term risk)");
            let book_clause = portfolio_hint
                .map(|p| format!("portfolio '{p}'"))
                .unwrap_or_else(|| {
                    "the user's default saved portfolio (call list_portfolios first)".to_string()
                });
            Ok(json!({
                "description": "Run a grounded hypothetical stress test against a portfolio.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "1. Call `list_portfolios` to locate {book_clause}.\n\
                             2. Call `profile_portfolio` to inspect key factor exposures.\n\
                             3. Call `run_stress_scenario` for {scenario_hint}.\n\
                             4. Summarize modeled P&L, active return vs benchmark, severity ladder, top factor/ticker drivers, plausibility band, and key risk diagnostics. Include the educational disclaimer."
                        ),
                    }
                }]
            }))
        }
        "portfolio_risk_review" => {
            let book_clause = portfolio_hint
                .map(|p| format!("portfolio '{p}'"))
                .unwrap_or_else(|| "the user's default saved portfolio".to_string());
            Ok(json!({
                "description": "Zero-LLM portfolio risk review across factors, 9 stress regimes, and 31 historical crises.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Perform a fast zero-LLM risk review of {book_clause}:\n\
                             1. Call `list_portfolios` to identify the exact portfolio ID.\n\
                             2. Call `profile_portfolio`, `run_stress_pack`, and `replay_historical_events` (limit=10).\n\
                             3. Present key hidden factor concentrations, worst stress pack regimes, worst historical replays, and actionable observations (with educational disclaimer)."
                        ),
                    }
                }]
            }))
        }
        "optimize_and_hedge_portfolio" => {
            let book_clause = portfolio_hint
                .map(|p| format!("portfolio '{p}'"))
                .unwrap_or_else(|| "the user's default saved portfolio".to_string());
            let goal_hint = args
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("stress_hardened");
            Ok(json!({
                "description": "Optimize and hedge a portfolio using nami's factor-risk & stress-aware optimizer.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Optimize {book_clause} with goal '{goal_hint}':\n\
                             1. Call `list_portfolios` to locate the exact portfolio ID and benchmark.\n\
                             2. Call `optimize_portfolio` with goal='{goal_hint}', sensible guardrails (e.g. max_weight, max_turnover), and liquid candidate_tickers such as ['CASH', 'SHY', 'TLT', 'GLD', 'USMV'] where appropriate.\n\
                             3. Present the before-vs-after volatility, factor vs. specific risk split, worst Stress Pack drawdown improvement, Risk-vs-Turnover frontier, and exact trade sheet. Offer to save the optimized book with `save_as_portfolio_name` or run a deep LLM stress test on it. Include the educational disclaimer."
                        ),
                    }
                }]
            }))
        }
        other => {
            if let Some(p) = crate::mcp_wealth::get_wealth_prompt(other, &args) {
                Ok(p)
            } else if let Some(p) = crate::mcp_predictive_stress::get_predictive_stress_prompt(
                predictive_stress_enabled,
                other,
                &args,
            ) {
                Ok(p)
            } else if let Some(p) = crate::mcp_personal_wealth::get_personal_wealth_prompt(
                personal_wealth_enabled,
                other,
                &args,
            ) {
                Ok(p)
            } else {
                Err((JSONRPC_INVALID_PARAMS, format!("Unknown prompt '{other}'.")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slow_discovery_audits_are_bounded_and_drain_without_loss() {
        use futures_util::FutureExt;
        use tokio::sync::oneshot;
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let (release, blocked) = oneshot::channel();
        let (sent, written) = oneshot::channel();
        submit_discovery_audit(&SLOTS, async move {
            blocked.await.unwrap();
            sent.send(()).unwrap();
        })
        .now_or_never()
        .expect("first write is detached");
        assert_eq!(SLOTS.available_permits(), 0);
        let (resume, second) = oneshot::channel();
        let mut overflow = Box::pin(submit_discovery_audit(&SLOTS, async move {
            second.await.unwrap();
        }));
        assert!(overflow.as_mut().now_or_never().is_none());
        resume.send(()).unwrap();
        overflow.await;
        release.send(()).unwrap();
        let _drained = SLOTS.acquire().await.unwrap();
        written.await.unwrap();
    }

    #[test]
    fn tool_catalog_has_unique_names_and_valid_schemas() {
        let tools = tool_definitions();
        assert_eq!(tools.len(), 35);
        let mut names = std::collections::HashSet::new();
        for t in &tools {
            let name = t["name"].as_str().expect("tool name");
            assert!(names.insert(name), "duplicate tool name {name}");
            assert_eq!(t["inputSchema"]["type"].as_str(), Some("object"));
            assert!(t["annotations"]["title"].as_str().is_some());
        }
        assert!(names.contains("run_monte_carlo"));
    }

    #[test]
    fn compact_mode_advertises_two_gateway_tools_and_cuts_schema_bytes_dramatically() {
        let cfg = nami_core::config::Config {
            predictive_stress_enabled: true,
            interactive_analysis_enabled: true,
            ..Default::default()
        };
        let compact = advertised_tool_definitions_for_mode(&cfg, McpToolMode::Compact);
        let full = advertised_tool_definitions_for_mode(&cfg, McpToolMode::Full);
        assert_eq!(compact.len(), 2);
        assert_eq!(compact[0]["name"], "nami_search");
        assert_eq!(compact[1]["name"], "nami_execute");
        assert_eq!(full.len(), 48);

        let compact_bytes = serde_json::to_string(&compact).unwrap().len();
        let full_bytes = serde_json::to_string(&full).unwrap().len();
        let savings_pct = (1.0 - compact_bytes as f64 / full_bytes as f64) * 100.0;
        assert!(
            savings_pct >= 90.0,
            "Expected >= 90% schema byte reduction in compact mode; got {savings_pct:.1}% ({compact_bytes}B vs {full_bytes}B)"
        );
    }

    #[test]
    fn initialize_negotiates_latest_and_compat_protocol_versions() {
        let cfg = nami_core::config::Config::default();
        let latest = handle_initialize(
            &cfg,
            McpToolMode::Full,
            &json!({ "protocolVersion": "2025-06-18" }),
        )
        .unwrap();
        assert_eq!(latest["protocolVersion"], MCP_PROTOCOL_LATEST);

        let compat = handle_initialize(
            &cfg,
            McpToolMode::Compact,
            &json!({ "protocolVersion": "2025-03-26" }),
        )
        .unwrap();
        assert_eq!(compat["protocolVersion"], MCP_PROTOCOL_COMPAT);
        assert_eq!(compat["_meta"]["mcp_tool_mode"], "compact");
        assert_eq!(compat["_meta"]["advertised_tool_count"], 2);

        let unknown = handle_initialize(
            &cfg,
            McpToolMode::Full,
            &json!({ "protocolVersion": "2099-01-01" }),
        )
        .unwrap();
        assert_eq!(unknown["protocolVersion"], MCP_PROTOCOL_LATEST);
    }

    #[test]
    fn request_wants_sse_triggers_only_for_long_running_tools_with_sse_accept() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        let long_msg = vec![json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "run_stress_scenario", "arguments": {} }
        })];
        let mc_via_exec = vec![json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "nami_execute",
                "arguments": { "tool": "run_monte_carlo", "arguments": {} }
            }
        })];
        let fast_msg = vec![json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "list_portfolios", "arguments": {} }
        })];
        assert!(request_wants_sse(&headers, &long_msg));
        assert!(request_wants_sse(&headers, &mc_via_exec));
        let mut preview = mc_via_exec.clone();
        preview[0]["params"]["arguments"]["dry_run"] = json!(true);
        assert!(!request_wants_sse(&headers, &preview));
        assert!(!request_wants_sse(&headers, &fast_msg));

        let mut json_only = HeaderMap::new();
        json_only.insert(ACCEPT, HeaderValue::from_static("application/json"));
        assert!(!request_wants_sse(&json_only, &long_msg));
    }

    #[test]
    fn resolve_mcp_scenario_text_defaults_to_auto_ai_when_omitted() {
        let empty = Map::new();
        let (scen_en, tag_en) =
            resolve_mcp_scenario_text(&empty, SupportedLanguage::En, false).unwrap();
        assert_eq!(scen_en, AUTO_MCP_SCENARIO_PROMPT_EN);
        assert_eq!(tag_en.as_deref(), Some("mcp_auto_scenario"));

        let (hor_ja, tag_ja) =
            resolve_mcp_scenario_text(&empty, SupportedLanguage::Ja, true).unwrap();
        assert_eq!(hor_ja, AUTO_MCP_HORIZON_PROMPT_JA);
        assert_eq!(tag_ja.as_deref(), Some("mcp_auto_horizon"));
    }
}
