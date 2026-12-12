use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::header::{CACHE_CONTROL, SET_COOKIE};
use http::{HeaderMap, HeaderValue, Uri};
use nami_core::schemas::UnlockRequest;

use crate::context::RequestContext;
use crate::errors::{ApiError, AppJson};
use crate::routes::{build_access_response, extract_context};
use crate::security;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/access", get(access))
        .route(
            "/api/auth/unlock",
            post(unlock).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/auth/lock",
            post(lock).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
}

/// `GET /api/access` — current access mode, capabilities, and market/sample dates.
pub async fn access(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
) -> Response {
    let ctx = extract_context(ext);
    let mode = state.access_mode(&headers, Some(&ctx));
    let payload = build_access_response(mode, state.passcode().is_some());
    let mut response = Json(payload).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `POST /api/auth/unlock` — validate passcode, enforce durable brute-force lockout,
/// and issue HTTP-only signed `nami_admin` session cookie.
pub async fn unlock(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    ext: Option<Extension<RequestContext>>,
    AppJson(body): AppJson<UnlockRequest>,
) -> Result<Response, ApiError> {
    let ctx = extract_context(ext);
    state.check_unlock_limit(&ctx)?;

    let key = if ctx.ip_hash.is_empty() {
        "unknown"
    } else {
        ctx.ip_hash.as_str()
    };

    // Durable, IP-hash-keyed brute-force lockout (read fails open on store outage;
    // a real lockout fails closed with 429 X-Error-Code: rate_limited).
    let locked = state
        .store
        .unlock_failure_count(key, state.config.unlock_window_seconds)
        .await
        .map(|count| count >= state.config.unlock_max_failures)
        .unwrap_or(false);
    if locked {
        return Err(ApiError::rate_limited(
            "Too many unlock attempts; try again later.",
        ));
    }

    let Some(expected) = state.passcode() else {
        return Err(ApiError::service_unavailable_uncoded(
            "Admin passcode is not configured.",
        ));
    };

    if !security::verify_passcode(&body.passcode, Some(&expected)) {
        let _ = state
            .store
            .record_failed_unlock(key, state.config.unlock_window_seconds)
            .await;
        return Err(ApiError::unauthorized("Incorrect passcode."));
    }

    let _ = state.store.clear_unlock_failures(key).await;

    let (is_https, is_prod) = state.cookie_flags(&headers, &uri);
    let Some(cookie_header) =
        security::build_set_admin_cookie_header(is_https, is_prod, Some(&expected))
    else {
        return Err(ApiError::service_unavailable_uncoded(
            "Admin passcode is not configured.",
        ));
    };

    state.audit("auth.unlock", "auth", None, Some(&ctx)).await;

    let payload = build_access_response("admin", true);
    let mut response = Json(payload).into_response();
    response.headers_mut().append(SET_COOKIE, cookie_header);
    Ok(response)
}

/// `POST /api/auth/lock` — clear admin cookie and return visitor access payload.
/// Accepts empty or `{}` JSON body seamlessly.
pub async fn lock(State(state): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    let (is_https, is_prod) = state.cookie_flags(&headers, &uri);
    let clear_header = security::build_clear_admin_cookie_header(is_https, is_prod);
    let payload = build_access_response("visitor", state.passcode().is_some());
    let mut response = Json(payload).into_response();
    response.headers_mut().append(SET_COOKIE, clear_header);
    response
}
