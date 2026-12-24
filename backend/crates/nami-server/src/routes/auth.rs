use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::header::{CACHE_CONTROL, SET_COOKIE};
use http::{HeaderMap, HeaderValue, Uri};
use nami_core::schemas::UnlockRequest;

use crate::context::RequestContext;
use crate::errors::{ApiError, AppJson};
use crate::routes::{build_access_response_all_flags, extract_context};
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
    let mfa_required = state
        .config
        .admin_totp_secret
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let payload = build_access_response_all_flags(
        mode,
        state.passcode().is_some(),
        mfa_required,
        state.config.predictive_stress_enabled,
        state.config.personal_wealth_enabled,
        state.config.interactive_analysis_enabled,
    );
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

    // Durable, IP-hash-keyed brute-force lockout (fails closed on store outage so
    // an attacker cannot bypass brute-force lockout by triggering store errors).
    let failure_count = state
        .store
        .unlock_failure_count(key, state.config.unlock_window_seconds)
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "Auth lockout store unavailable; failing closed");
            ApiError::service_unavailable_uncoded(
                "Authentication lockout verification is temporarily unavailable.",
            )
        })?;
    if failure_count >= state.config.unlock_max_failures {
        return Err(ApiError::rate_limited(
            "Too many unlock attempts; try again later.",
        ));
    }

    let Some(expected) = state.passcode() else {
        return Err(ApiError::service_unavailable_uncoded(
            "Admin passcode is not configured.",
        ));
    };

    let passcode_ok = security::verify_passcode(&body.passcode, Some(&expected));
    let mfa_secret = state
        .config
        .admin_totp_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mfa_required = mfa_secret.is_some();

    // Evaluate both passcode and single-use TOTP before returning a unified auth error
    // when MFA is configured, eliminating the two-stage passcode oracle.
    let mfa_ok = match mfa_secret {
        Some(secret) => {
            if passcode_ok {
                let code = body.totp_code.as_deref().unwrap_or("");
                let now_unix = chrono::Utc::now().timestamp().max(0) as u64;
                security::verify_and_claim_totp_code(secret, code, now_unix)
            } else {
                false
            }
        }
        None => true,
    };

    if !passcode_ok || !mfa_ok {
        let _ = state
            .store
            .record_failed_unlock(key, state.config.unlock_window_seconds)
            .await;
        let msg = if mfa_required {
            "Invalid admin credentials or authenticator code."
        } else {
            "Incorrect passcode."
        };
        return Err(ApiError::unauthorized(msg));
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

    let payload = build_access_response_all_flags(
        "admin",
        true,
        mfa_required,
        state.config.predictive_stress_enabled,
        state.config.personal_wealth_enabled,
        state.config.interactive_analysis_enabled,
    );
    let mut response = Json(payload).into_response();
    response.headers_mut().append(SET_COOKIE, cookie_header);
    Ok(response)
}

/// `POST /api/auth/lock` — clear admin cookie and return visitor access payload.
/// Accepts empty or `{}` JSON body seamlessly.
pub async fn lock(State(state): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    // Only a genuine session enters the bounded revocation list, or made-up cookies
    // could push real entries out of it.
    if state.access_mode(&headers, None) == "admin" {
        if let Some(raw_cookie) = security::extract_cookie(&headers, security::COOKIE_NAME) {
            security::revoke_admin_token(&raw_cookie);
        }
    }
    let (is_https, is_prod) = state.cookie_flags(&headers, &uri);
    let clear_header = security::build_clear_admin_cookie_header(is_https, is_prod);
    let mfa_required = state
        .config
        .admin_totp_secret
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let payload = build_access_response_all_flags(
        "visitor",
        state.passcode().is_some(),
        mfa_required,
        false,
        false,
        false,
    );
    let mut response = Json(payload).into_response();
    response.headers_mut().append(SET_COOKIE, clear_header);
    response
}
