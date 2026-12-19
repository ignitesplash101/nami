use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Query, Request};
use axum::response::{IntoResponse, Response};
use axum::Json;
use http::header::{HeaderName, HeaderValue};
use http::request::Parts;
use http::StatusCode;
use nami_core::errors::NamiError;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::middleware::{ERROR_CLASS_HEADER, ERROR_CODE_HEADER};

/// Structured HTTP API error emitting JSON `{"detail": ...}` and an optional
/// machine-readable `X-Error-Code` response header.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: Option<&'static str>,
    pub error_class: Option<&'static str>,
    pub body: Value,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: None,
            error_class: None,
            body: json!({ "detail": detail.into() }),
        }
    }

    pub fn with_detail_value(status: StatusCode, detail: Value) -> Self {
        Self {
            status,
            code: None,
            error_class: None,
            body: json!({ "detail": detail }),
        }
    }

    pub fn coded(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: Some(code),
            error_class: None,
            body: json!({ "detail": detail.into() }),
        }
    }

    pub fn with_class(mut self, cls: &'static str) -> Self {
        self.error_class = Some(cls);
        self
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub fn bad_request_errors(errors: Vec<String>) -> Self {
        Self::with_detail_value(StatusCode::BAD_REQUEST, json!({ "errors": errors }))
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, detail)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::CONFLICT, "conflict", detail)
    }

    pub fn gone(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, detail)
    }

    pub fn too_large(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, detail)
    }

    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
    }

    pub fn unprocessable_errors(errors: Vec<String>) -> Self {
        Self::with_detail_value(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({ "errors": errors }),
        )
    }

    pub fn rate_limited(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::TOO_MANY_REQUESTS, "rate_limited", detail)
    }

    pub fn run_cap(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::TOO_MANY_REQUESTS, "run_cap", detail)
    }

    pub fn budget_exhausted(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::TOO_MANY_REQUESTS, "budget_exhausted", detail)
    }

    pub fn rerun_required(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::UNPROCESSABLE_ENTITY, "rerun_required", detail)
    }

    pub fn marking_unavailable(detail: impl Into<String>) -> Self {
        Self::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "marking_unavailable",
            detail,
        )
    }

    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::coded(StatusCode::SERVICE_UNAVAILABLE, "unavailable", detail)
    }

    pub fn service_unavailable_uncoded(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, detail)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(self.body)).into_response();
        if let Some(code) = self.code {
            if let Ok(val) = HeaderValue::from_str(code) {
                response
                    .headers_mut()
                    .insert(HeaderName::from_static(ERROR_CODE_HEADER), val);
            }
        }
        if let Some(cls) = self.error_class {
            if let Ok(val) = HeaderValue::from_str(cls) {
                response
                    .headers_mut()
                    .insert(HeaderName::from_static(ERROR_CLASS_HEADER), val);
            }
        }
        response
    }
}

/// Custom JSON extractor translating Axum deserialization / unknown-field /
/// syntax rejections into FastAPI-compatible HTTP 422 `{"detail": "..."}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppJson<T>(pub T);

impl<S, T> FromRequest<S> for AppJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(AppJson(value)),
            Err(rejection) => match rejection {
                JsonRejection::BytesRejection(err)
                    if err.status() == StatusCode::PAYLOAD_TOO_LARGE =>
                {
                    Err(ApiError::too_large(err.body_text()))
                }
                JsonRejection::JsonDataError(err) => Err(ApiError::unprocessable(err.body_text())),
                JsonRejection::JsonSyntaxError(err) => {
                    Err(ApiError::unprocessable(err.body_text()))
                }
                JsonRejection::MissingJsonContentType(err) => {
                    Err(ApiError::unprocessable(err.body_text()))
                }
                JsonRejection::BytesRejection(err) => Err(ApiError::unprocessable(err.body_text())),
                other => Err(ApiError::unprocessable(other.body_text())),
            },
        }
    }
}

/// Custom Query extractor translating invalid query parameters (e.g. invalid
/// `lang` enum value) into HTTP 422 `{"detail": "..."}` to match FastAPI.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for AppQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(AppQuery(value)),
            Err(rejection) => {
                let message = match rejection {
                    QueryRejection::FailedToDeserializeQueryString(err) => err.body_text(),
                    other => other.body_text(),
                };
                Err(ApiError::unprocessable(message))
            }
        }
    }
}

/// Map domain errors produced by `/api/scenarios/run` and `/api/scenarios/decompose`.
pub fn map_run_error(err: NamiError) -> ApiError {
    match err {
        NamiError::RunCapExceeded(msg) => ApiError::run_cap(msg),
        NamiError::BudgetExceeded(msg) => ApiError::budget_exhausted(msg),
        NamiError::MarkingUnavailable(msg) => ApiError::marking_unavailable(msg),
        NamiError::InsufficientHistory(msg) => ApiError::unprocessable(msg),
        NamiError::Validation(msg) => ApiError::unprocessable(msg),
        NamiError::ValidationList(errs) => ApiError::unprocessable_errors(errs),
        NamiError::GeminiTransient(msg) => ApiError::unavailable(msg).with_class("model"),
        NamiError::ScenarioCacheUnavailable(msg)
        | NamiError::StoreUnavailable(msg)
        | NamiError::Unavailable(msg) => ApiError::unavailable(msg).with_class("provider"),
        NamiError::RateLimited(msg) => ApiError::rate_limited(msg),
        NamiError::Forbidden(msg) => ApiError::forbidden(msg),
        NamiError::Unauthorized(msg) => ApiError::unauthorized(msg),
        NamiError::NotFound(msg) => ApiError::not_found(msg),
        NamiError::Conflict(msg) => ApiError::conflict(msg),
        NamiError::Expired(msg) => ApiError::gone(msg),
        NamiError::TooLarge(msg) => ApiError::too_large(msg),
        NamiError::RerunRequired(msg) => ApiError::rerun_required(msg),
        NamiError::Config(msg) | NamiError::Internal(msg) => ApiError::internal(msg),
    }
}

/// Map domain errors produced by `/api/scenarios/adjust-shocks`, preserving exact
/// precedence between cache/Gemini outages (503 `unavailable`), expired cache keys
/// (410), marking failures (503 `marking_unavailable`), insufficient history (422),
/// and LLM `rerun_required` rejections (422 `rerun_required`).
pub fn map_adjust_error(err: NamiError) -> ApiError {
    match err {
        NamiError::RunCapExceeded(msg) => ApiError::run_cap(msg),
        NamiError::BudgetExceeded(msg) => ApiError::budget_exhausted(msg),
        NamiError::Expired(msg) => ApiError::gone(msg),
        NamiError::GeminiTransient(msg) => ApiError::unavailable(msg).with_class("model"),
        NamiError::ScenarioCacheUnavailable(msg) => {
            ApiError::unavailable(msg).with_class("provider")
        }
        NamiError::MarkingUnavailable(msg) => ApiError::marking_unavailable(msg),
        NamiError::InsufficientHistory(msg) => ApiError::unprocessable(msg),
        NamiError::RerunRequired(msg) => ApiError::rerun_required(msg),
        NamiError::Validation(msg) => ApiError::bad_request(msg),
        NamiError::ValidationList(errs) => ApiError::bad_request_errors(errs),
        NamiError::StoreUnavailable(msg) | NamiError::Unavailable(msg) => {
            ApiError::unavailable(msg)
        }
        other => map_run_error(other),
    }
}

/// Map domain errors produced by LLM-free engine endpoints (profile, events replay,
/// stress pack, shock completion).
pub fn map_free_engine_error(err: NamiError) -> ApiError {
    match err {
        NamiError::MarkingUnavailable(msg) => ApiError::marking_unavailable(msg),
        NamiError::InsufficientHistory(msg) => ApiError::unprocessable(msg),
        NamiError::Validation(msg) => ApiError::bad_request(msg),
        NamiError::ValidationList(errs) => ApiError::bad_request_errors(errs),
        NamiError::GeminiTransient(msg) => ApiError::unavailable(msg).with_class("model"),
        NamiError::ScenarioCacheUnavailable(msg)
        | NamiError::StoreUnavailable(msg)
        | NamiError::Unavailable(msg) => ApiError::unavailable(msg).with_class("provider"),
        other => map_run_error(other),
    }
}

/// Map domain errors produced by pure `nami-analysis` engines (`apply_threshold_mutation`,
/// `compute_comparison_set`, `compute_ordered_comparison`), preserving exact HTTP 400 / 409 codes.
pub fn map_analysis_error(err: NamiError) -> ApiError {
    match err {
        NamiError::Validation(msg) => ApiError::bad_request(msg),
        NamiError::Conflict(msg) => ApiError::conflict(msg),
        other => map_run_error(other),
    }
}

/// Map persistence-store errors on saved-analytics endpoints: preserves 404/413/422
/// untouched and converts backend/credential/index errors into coded 503 `unavailable`
/// with `"Saved-analytics store unavailable: {err}"`.
pub fn map_store_error(err: NamiError) -> ApiError {
    match err {
        NamiError::NotFound(msg) => ApiError::not_found(msg),
        NamiError::Conflict(msg) => ApiError::conflict(msg),
        NamiError::TooLarge(msg) => ApiError::too_large(msg),
        NamiError::Validation(msg) => ApiError::unprocessable(msg),
        NamiError::ValidationList(errs) => ApiError::unprocessable_errors(errs),
        NamiError::Forbidden(msg) => ApiError::forbidden(msg),
        NamiError::Unauthorized(msg) => ApiError::unauthorized(msg),
        other => ApiError::unavailable(format!("Saved-analytics store unavailable: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::routing::{get, post};
    use axum::Router;
    use serde::Deserialize;
    use tower::ServiceExt;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictPayload {
        name: String,
    }

    #[derive(Deserialize)]
    struct StrictQuery {
        lang: nami_core::schemas::SupportedLanguage,
    }

    #[tokio::test]
    async fn app_json_returns_422_on_unknown_fields_and_malformed_json() {
        let app = Router::new().route(
            "/test",
            post(|AppJson(p): AppJson<StrictPayload>| async move { p.name }),
        );

        let unknown = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method("POST")
                    .uri("/test")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"ok","extra":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value =
            serde_json::from_slice(&to_bytes(unknown.into_body(), 4096).await.unwrap()).unwrap();
        assert!(body.get("detail").and_then(Value::as_str).is_some());

        let bad_syntax = app
            .oneshot(
                http::Request::builder()
                    .method("POST")
                    .uri("/test")
                    .header("content-type", "application/json")
                    .body(Body::from("{not json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_syntax.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn app_query_returns_422_on_invalid_enum() {
        let app = Router::new().route(
            "/q",
            get(|AppQuery(q): AppQuery<StrictQuery>| async move { q.lang.as_str() }),
        );

        let resp = app
            .oneshot(
                http::Request::builder()
                    .uri("/q?lang=fr")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn error_mappers_preserve_exact_status_and_codes() {
        let run_cap = map_run_error(NamiError::RunCapExceeded("cap".into()));
        assert_eq!(run_cap.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(run_cap.code, Some("run_cap"));

        let budget = map_run_error(NamiError::BudgetExceeded("budget".into()));
        assert_eq!(budget.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(budget.code, Some("budget_exhausted"));

        let rerun = map_adjust_error(NamiError::RerunRequired("new mechanism".into()));
        assert_eq!(rerun.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(rerun.code, Some("rerun_required"));

        let cache_down = map_adjust_error(NamiError::ScenarioCacheUnavailable("403".into()));
        assert_eq!(cache_down.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(cache_down.code, Some("unavailable"));

        let expired = map_adjust_error(NamiError::Expired("gone".into()));
        assert_eq!(expired.status, StatusCode::GONE);
        assert_eq!(expired.code, None);

        let store_413 = map_store_error(NamiError::TooLarge("too big".into()));
        assert_eq!(store_413.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(store_413.code, None);

        let store_503 = map_store_error(NamiError::StoreUnavailable("missing db".into()));
        assert_eq!(store_503.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(store_503.code, Some("unavailable"));
        assert_eq!(
            store_503.body["detail"].as_str().unwrap(),
            "Saved-analytics store unavailable: missing db"
        );
    }
}
