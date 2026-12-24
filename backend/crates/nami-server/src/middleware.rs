use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::{Body, HttpBody};
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::FutureExt;
use http::header::{self, HeaderName, HeaderValue};
use http::HeaderMap;
use tokio_stream::StreamExt;
use tower::{Layer, Service};
use tower_http::compression::predicate::{NotForContentType, Predicate, SizeAbove};
use tower_http::compression::{Compression, CompressionLayer};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

use crate::context::{new_request_id, RequestContext};
use crate::logging::emit_access_log;

pub const REQUEST_ID_HEADER: &str = "x-request-id";
pub const SYNTHETIC_HEADER: &str = "x-nami-synthetic";
pub const ERROR_CODE_HEADER: &str = "x-error-code";
/// Internal header populated by `ApiError` and stripped by middleware after tagging
/// the structured access log's `error_class` (`validation` / `auth` / `rate_limit` / `provider` / `model` / `server`).
pub const ERROR_CLASS_HEADER: &str = "x-nami-internal-error-class";

/// Minimum body size (bytes) eligible for gzip compression.
pub const MIN_COMPRESSION_BYTES: u16 = 1024;

/// SSE streaming paths that MUST bypass gzip compression so deflate buffers never
/// stall progress events or keepalive heartbeats.
pub const SSE_STREAM_PATHS: [&str; 11] = [
    "/api/scenarios/run-stream",
    "/api/scenarios/decompose-stream",
    "/api/scenarios/adjust-shocks-stream",
    "/api/scenarios/horizon-path-stream",
    "/api/portfolios/profile-stream",
    "/api/portfolios/events-replay-stream",
    "/api/portfolios/stress-pack-stream",
    "/api/portfolios/optimize-stream",
    "/mcp",
    "/mcp/compact",
    "/mcp/full",
];

pub fn is_sse_stream_path(path: &str) -> bool {
    SSE_STREAM_PATHS.contains(&path)
}

fn is_routable_v4(addr: Ipv4Addr) -> bool {
    let o = addr.octets();
    let is_this_network = o[0] == 0; // 0.0.0.0/8 (includes 0.0.0.0)
    let is_cgnat = o[0] == 100 && (o[1] & 0b1100_0000) == 64; // 100.64.0.0/10
    let is_ietf_protocol = o[0] == 192 && o[1] == 0 && o[2] == 0; // 192.0.0.0/24
    let is_benchmarking = o[0] == 198 && (o[1] == 18 || o[1] == 19); // 198.18.0.0/15
    let is_reserved = o[0] >= 240; // 240.0.0.0/4 (includes 255.255.255.255)

    !(addr.is_private()
        || addr.is_loopback()
        || addr.is_link_local()
        || addr.is_broadcast()
        || addr.is_documentation()
        || addr.is_unspecified()
        || addr.is_multicast()
        || is_this_network
        || is_cgnat
        || is_ietf_protocol
        || is_benchmarking
        || is_reserved)
}

fn is_routable_v6(addr: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = addr.to_ipv4_mapped() {
        return is_routable_v4(mapped_v4);
    }
    let segs = addr.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00; // fc00::/7
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80; // fe80::/10
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0; // fec0::/10 (deprecated)
    let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8; // 2001:db8::/32
    let is_discard = segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;

    !(addr.is_loopback()
        || addr.is_unspecified()
        || addr.is_multicast()
        || is_ula
        || is_link_local
        || is_site_local
        || is_documentation
        || is_discard)
}

/// Return true iff `ip` parses as a publicly routable IPv4 or IPv6 address.
pub fn is_routable_ip(ip: &str) -> bool {
    match ip.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => is_routable_v4(v4),
        Ok(IpAddr::V6(v6)) => is_routable_v6(v6),
        Err(_) => false,
    }
}

/// Canonicalize a client IP for rate-limiting and hashing: normalizes IPv4-mapped IPv6
/// back to IPv4 and aggregates public IPv6 addresses to `/64` so a single `/64` host
/// allocation cannot rotate `/128` suffixes to bypass rate limits or lockouts.
pub fn canonicalize_client_ip(addr: IpAddr) -> String {
    match addr {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return mapped_v4.to_string();
            }
            if v6.is_loopback() || v6.is_unspecified() {
                return v6.to_string();
            }
            let segs = v6.segments();
            let prefix = Ipv6Addr::new(segs[0], segs[1], segs[2], segs[3], 0, 0, 0, 0);
            format!("{prefix}/64")
        }
    }
}

/// Best-effort trusted client IP: scans `X-Forwarded-For` RIGHT-TO-LEFT and returns the
/// first publicly routable hop (ignoring attacker-prepended left entries), falling back
/// to `peer`, then `"unknown"`. IPv6 addresses are aggregated to `/64`.
pub fn client_ip_from_headers(headers: &HeaderMap, peer: Option<IpAddr>) -> String {
    let xff_values: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();

    for raw_header in xff_values.into_iter().rev() {
        for hop in raw_header.split(',').rev() {
            let trimmed = hop.trim();
            if !trimmed.is_empty() && is_routable_ip(trimmed) {
                if let Ok(parsed) = trimmed.parse::<IpAddr>() {
                    return canonicalize_client_ip(parsed);
                }
            }
        }
    }

    if let Some(peer_ip) = peer {
        return canonicalize_client_ip(peer_ip);
    }

    "unknown".to_string()
}

fn sanitize_request_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

struct AccessLogGuard<F>
where
    F: FnOnce(&RequestContext, &str, &str, u16, f64),
{
    ctx: RequestContext,
    method: String,
    path: String,
    status: u16,
    start: Instant,
    logger: Option<F>,
}

impl<F> AccessLogGuard<F>
where
    F: FnOnce(&RequestContext, &str, &str, u16, f64),
{
    fn finish(&mut self) {
        if let Some(log_fn) = self.logger.take() {
            let latency_ms = self.start.elapsed().as_secs_f64() * 1000.0;
            log_fn(&self.ctx, &self.method, &self.path, self.status, latency_ms);
        }
    }
}

impl<F> Drop for AccessLogGuard<F>
where
    F: FnOnce(&RequestContext, &str, &str, u16, f64),
{
    fn drop(&mut self) {
        self.finish();
    }
}

/// Axum middleware attaching [`RequestContext`], echoing/injecting `X-Request-ID`,
/// and deferring the structured `nami.access` log until the response body completes.
pub async fn request_context_middleware(req: Request, next: Next) -> Response {
    request_context_middleware_with_logger(req, next, emit_access_log).await
}

/// Testable core of [`request_context_middleware`] accepting a custom access-log emitter.
pub async fn request_context_middleware_with_logger<F>(
    mut req: Request,
    next: Next,
    logger: F,
) -> Response
where
    F: FnOnce(&RequestContext, &str, &str, u16, f64) + Send + 'static,
{
    let request_id = sanitize_request_id(
        req.headers()
            .get(REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok()),
    )
    .unwrap_or_else(new_request_id);

    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let client_ip = client_ip_from_headers(req.headers(), peer_ip);

    let ctx = RequestContext::new(request_id.clone(), client_ip);

    let is_synthetic = req
        .headers()
        .get(SYNTHETIC_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        });
    if is_synthetic {
        ctx.tag_synthetic(true);
    }

    let is_https = req
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.rsplit(',').next())
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
        || req.uri().scheme_str() == Some("https");

    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    if let Some(matched) = req.extensions().get::<axum::extract::MatchedPath>() {
        ctx.tag_route(matched.as_str());
    }
    req.extensions_mut().insert(ctx.clone());

    let start = Instant::now();
    let response = next.run(req).await;

    let (mut parts, body) = response.into_parts();
    if let Ok(val) = HeaderValue::from_str(&request_id) {
        parts
            .headers
            .insert(HeaderName::from_static(REQUEST_ID_HEADER), val);
    }
    // Baseline defensive HTTP security headers on all API & SPA responses.
    parts
        .headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    parts
        .headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    parts
        .headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("strict-origin-when-cross-origin"));
    parts
        .headers
        .entry(HeaderName::from_static("permissions-policy"))
        .or_insert(HeaderValue::from_static(
            "camera=(), microphone=(), geolocation=()",
        ));
    // API replies can hold private books. A route that is safe to cache says so itself.
    if path.starts_with("/api/") {
        parts
            .headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    if is_https {
        parts
            .headers
            .entry(header::STRICT_TRANSPORT_SECURITY)
            .or_insert(HeaderValue::from_static(
                "max-age=31536000; includeSubDomains",
            ));
    }

    // Preserve exact byte length on Content-Length before converting to a streaming body
    // so outer SizeAbove compression predicates stay accurate in either layer order.
    if !parts.headers.contains_key(header::CONTENT_LENGTH) {
        if let Some(exact_len) = HttpBody::size_hint(&body).exact() {
            if let Ok(val) = HeaderValue::from_str(&exact_len.to_string()) {
                parts.headers.insert(header::CONTENT_LENGTH, val);
            }
        }
    }

    if let Some(code) = parts
        .headers
        .get(ERROR_CODE_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        if !code.is_empty() {
            ctx.tag_error_code(code);
        }
    }

    if let Some(cls) = parts
        .headers
        .remove(ERROR_CLASS_HEADER)
        .and_then(|v| v.to_str().ok().map(str::to_string))
    {
        if !cls.is_empty() {
            ctx.tag_error_class(cls);
        }
    }

    let status = parts.status.as_u16();
    if status >= 400 && ctx.snapshot_tags().error_class.is_none() {
        let cls = match status {
            401 | 403 => "auth",
            429 => "rate_limit",
            400 | 404 | 405 | 409 | 410 | 413 | 415 | 422 => "validation",
            502..=504 => "provider",
            500..=599 => "server",
            _ => "validation",
        };
        ctx.tag_error_class(cls);
    }
    let guard = AccessLogGuard {
        ctx,
        method,
        path,
        status,
        start,
        logger: Some(logger),
    };

    let data_stream = body.into_data_stream();
    let wrapped =
        futures_util::stream::unfold((data_stream, guard), |(mut stream, mut guard)| async move {
            match stream.next().await {
                Some(chunk) => Some((chunk, (stream, guard))),
                None => {
                    guard.finish();
                    None
                }
            }
        });

    Response::from_parts(parts, Body::from_stream(wrapped))
}

#[derive(Clone, Copy, Debug)]
struct SsePathBypass;

/// Compression predicate disabling gzip for SSE paths/content-types and bodies < 1024 bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct SseAwarePredicate;

impl Predicate for SseAwarePredicate {
    fn should_compress<B>(&self, response: &http::Response<B>) -> bool
    where
        B: HttpBody,
    {
        if response.extensions().get::<SsePathBypass>().is_some() {
            return false;
        }
        if !NotForContentType::SSE.should_compress(response) {
            return false;
        }
        SizeAbove::new(MIN_COMPRESSION_BYTES).should_compress(response)
    }
}

/// Inner service that stamps `SsePathBypass` on responses originating from `SSE_STREAM_PATHS`.
#[derive(Clone, Debug)]
pub struct SsePathTagService<S> {
    inner: S,
}

fn tag_sse_response<B, E>(
    res: std::result::Result<http::Response<B>, E>,
) -> std::result::Result<http::Response<B>, E> {
    res.map(|mut response| {
        response.extensions_mut().insert(SsePathBypass);
        response
    })
}

fn passthrough_response<B, E>(
    res: std::result::Result<http::Response<B>, E>,
) -> std::result::Result<http::Response<B>, E> {
    res
}

type ResponseMapper<B, E> =
    fn(std::result::Result<http::Response<B>, E>) -> std::result::Result<http::Response<B>, E>;

impl<S, ReqBody, ResBody> Service<http::Request<ReqBody>> for SsePathTagService<S>
where
    S: Service<http::Request<ReqBody>, Response = http::Response<ResBody>>,
{
    type Response = http::Response<ResBody>;
    type Error = S::Error;
    type Future = futures_util::future::Map<S::Future, ResponseMapper<ResBody, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: http::Request<ReqBody>) -> Self::Future {
        let mapper: ResponseMapper<ResBody, S::Error> = if is_sse_stream_path(req.uri().path()) {
            tag_sse_response
        } else {
            passthrough_response
        };
        self.inner.call(req).map(mapper)
    }
}

/// Tower layer applying gzip compression everywhere EXCEPT `SSE_STREAM_PATHS`,
/// `text/event-stream` responses, and responses smaller than 1024 bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct SseAwareCompressionLayer;

impl<S> Layer<S> for SseAwareCompressionLayer {
    type Service = Compression<SsePathTagService<S>, SseAwarePredicate>;

    fn layer(&self, inner: S) -> Self::Service {
        CompressionLayer::new()
            .gzip(true)
            .compress_when(SseAwarePredicate)
            .layer(SsePathTagService { inner })
    }
}

/// Construct the SSE-aware gzip compression layer.
pub fn build_sse_aware_compression_layer() -> SseAwareCompressionLayer {
    SseAwareCompressionLayer
}

/// Build an opt-in CORS layer exposing `X-Request-ID` and `X-Error-Code`.
/// Returns `None` when `origins` is empty (same-origin default).
/// Security invariant (CWE-942): wildcard `"*"` NEVER enables `allow_credentials(true)`.
pub fn build_cors_layer(origins: &[String]) -> Option<CorsLayer> {
    let cleaned: Vec<&str> = origins
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return None;
    }

    if cleaned.contains(&"*") {
        tracing::warn!(
            "CORS_ALLOW_ORIGINS contains '*'; disabling Access-Control-Allow-Credentials to prevent credentialed cross-origin reflection."
        );
        return Some(
            CorsLayer::new()
                .allow_origin(AllowOrigin::any())
                .allow_methods(AllowMethods::mirror_request())
                .allow_headers(AllowHeaders::mirror_request())
                .expose_headers([
                    HeaderName::from_static(REQUEST_ID_HEADER),
                    HeaderName::from_static(ERROR_CODE_HEADER),
                ]),
        );
    }

    let parsed: Vec<HeaderValue> = cleaned
        .into_iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();
    if parsed.is_empty() {
        return None;
    }

    Some(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(parsed))
            .allow_credentials(true)
            .allow_methods(AllowMethods::mirror_request())
            .allow_headers(AllowHeaders::mirror_request())
            .expose_headers([
                HeaderName::from_static(REQUEST_ID_HEADER),
                HeaderName::from_static(ERROR_CODE_HEADER),
            ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::build_access_log_payload;
    use crate::sse::{sse_channel, sse_response_from_rx, ChannelProgressSink, SseEvent};
    use axum::body::to_bytes;
    use axum::extract::Extension;
    use axum::middleware::from_fn;
    use axum::routing::{get, post};
    use axum::Router;
    use http::{Method, StatusCode};
    use nami_core::traits::ProgressSink;
    use serde_json::{Map, Value};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    #[test]
    fn is_routable_ip_rejects_private_loopback_link_local_cgnat_and_special_ranges() {
        // Routable public IPv4 & IPv6
        assert!(is_routable_ip("8.8.8.8"));
        assert!(is_routable_ip("1.1.1.1"));
        assert!(is_routable_ip("100.63.255.255"));
        assert!(is_routable_ip("100.128.0.1"));
        assert!(is_routable_ip("172.15.0.1"));
        assert!(is_routable_ip("172.32.0.1"));
        assert!(is_routable_ip("2606:4700:4700::1111"));
        assert!(is_routable_ip("2001:4860:4860::8888"));
        assert!(is_routable_ip("::ffff:8.8.8.8"));

        // Non-routable IPv4
        assert!(!is_routable_ip("10.0.0.1"));
        assert!(!is_routable_ip("172.16.0.1"));
        assert!(!is_routable_ip("172.31.255.254"));
        assert!(!is_routable_ip("192.168.1.10"));
        assert!(!is_routable_ip("100.64.0.1"));
        assert!(!is_routable_ip("100.127.255.254"));
        assert!(!is_routable_ip("127.0.0.1"));
        assert!(!is_routable_ip("169.254.169.254"));
        assert!(!is_routable_ip("0.0.0.0"));
        assert!(!is_routable_ip("255.255.255.255"));
        assert!(!is_routable_ip("192.0.2.1"));
        assert!(!is_routable_ip("198.51.100.1"));
        assert!(!is_routable_ip("203.0.113.1"));
        assert!(!is_routable_ip("224.0.0.1"));

        // Non-routable IPv6 & invalid strings
        assert!(!is_routable_ip("::1"));
        assert!(!is_routable_ip("::"));
        assert!(!is_routable_ip("fc00::1"));
        assert!(!is_routable_ip("fd12:3456::1"));
        assert!(!is_routable_ip("fe80::1"));
        assert!(!is_routable_ip("ff02::1"));
        assert!(!is_routable_ip("2001:db8::1"));
        assert!(!is_routable_ip("::ffff:10.0.0.1"));
        assert!(!is_routable_ip("::ffff:127.0.0.1"));
        assert!(!is_routable_ip("not-an-ip"));
        assert!(!is_routable_ip(""));
    }

    #[test]
    fn client_ip_scans_xff_right_to_left_defeating_left_spoofing() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.1.1.1, 8.8.8.8, 10.0.0.2"),
        );
        assert_eq!(
            client_ip_from_headers(&headers, Some("127.0.0.1".parse().unwrap())),
            "8.8.8.8"
        );

        let mut spoofed = HeaderMap::new();
        spoofed.insert(
            "x-forwarded-for",
            HeaderValue::from_static("9.9.9.9, 8.8.8.8"),
        );
        assert_eq!(client_ip_from_headers(&spoofed, None), "8.8.8.8");

        // All private hops -> fall back to peer IP.
        let mut private_only = HeaderMap::new();
        private_only.insert(
            "x-forwarded-for",
            HeaderValue::from_static("10.0.0.5, 192.168.0.1, 100.64.1.2"),
        );
        assert_eq!(
            client_ip_from_headers(&private_only, Some("7.7.7.7".parse().unwrap())),
            "7.7.7.7"
        );

        // No XFF and no peer -> "unknown".
        assert_eq!(client_ip_from_headers(&HeaderMap::new(), None), "unknown");
    }

    #[tokio::test]
    async fn middleware_echoes_request_id_and_defers_access_log_until_sse_completes() {
        let captured: Arc<Mutex<Vec<Map<String, Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_mw = captured.clone();

        let app = Router::new()
            .route(
                "/api/scenarios/run-stream",
                post(|Extension(ctx): Extension<RequestContext>| async move {
                    let (tx, rx) = sse_channel();
                    let sink = ChannelProgressSink::new(tx.clone(), Some(ctx));
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        sink.stage("cache_check", "done");
                        sink.cache_hit(true);
                        let _ = tx
                            .send(SseEvent::Done {
                                result: serde_json::json!({"ok": true}),
                            })
                            .await;
                    });
                    sse_response_from_rx(rx)
                }),
            )
            .layer(from_fn(move |req, next| {
                let sink = captured_mw.clone();
                async move {
                    request_context_middleware_with_logger(
                        req,
                        next,
                        move |ctx, method, path, status, latency_ms| {
                            sink.lock().unwrap().push(build_access_log_payload(
                                ctx, method, path, status, latency_ms,
                            ));
                        },
                    )
                    .await
                }
            }));

        let request = http::Request::builder()
            .method(Method::POST)
            .uri("/api/scenarios/run-stream")
            .header(REQUEST_ID_HEADER, "trace-abc")
            .header(SYNTHETIC_HEADER, "1")
            .header("x-forwarded-for", "1.1.1.1, 8.8.8.8")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(REQUEST_ID_HEADER).unwrap(),
            "trace-abc"
        );

        // Before draining the SSE body, the deferred access log has NOT fired yet.
        assert!(captured.lock().unwrap().is_empty());

        let body_bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let body_text = String::from_utf8(body_bytes.to_vec()).unwrap();
        assert!(body_text.starts_with(": connected\n\n"));

        // After draining the SSE stream, the log includes `cache_hit: true` set by the worker.
        let logs = captured.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["request_id"], "trace-abc");
        assert_eq!(logs[0]["path"], "/api/scenarios/run-stream");
        assert_eq!(logs[0]["method"], "POST");
        assert_eq!(logs[0]["status"], 200);
        assert_eq!(logs[0]["cache_hit"], true);
        assert_eq!(logs[0]["synthetic"], true);
    }

    #[tokio::test]
    async fn compression_layer_gzips_large_json_skips_small_bodies_and_bypasses_all_sse_paths() {
        let large_payload = "x".repeat(4096);
        let large_for_json = large_payload.clone();
        let large_for_sse = large_payload.clone();

        let mut app = Router::new()
            .route("/api/small", get(|| async { "small" }))
            .route(
                "/api/large",
                get(move || async move { large_for_json.clone() }),
            );

        for path in SSE_STREAM_PATHS {
            let body = large_for_sse.clone();
            app = app.route(path, post(move || async move { body.clone() }));
        }

        let app = app.layer(build_sse_aware_compression_layer());

        // Large regular response -> gzipped.
        let large_resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/api/large")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            large_resp
                .headers()
                .get(header::CONTENT_ENCODING)
                .map(|v| v.to_str().unwrap()),
            Some("gzip")
        );

        // Small response (< 1024 bytes) -> NOT gzipped.
        let small_resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/api/small")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(small_resp.headers().get(header::CONTENT_ENCODING).is_none());

        // Every SSE stream path bypasses gzip even when body > 1024 bytes.
        for path in SSE_STREAM_PATHS {
            let sse_resp = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .method(Method::POST)
                        .uri(path)
                        .header(header::ACCEPT_ENCODING, "gzip")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(
                sse_resp.headers().get(header::CONTENT_ENCODING).is_none(),
                "expected no gzip encoding on SSE path {path}"
            );
        }
    }

    #[tokio::test]
    async fn cors_layer_exposes_request_id_and_error_code_with_credentials() {
        assert!(build_cors_layer(&[]).is_none());

        let cors = build_cors_layer(&["https://nami.example".to_string()]).unwrap();
        let app = Router::new()
            .route("/api/health", get(|| async { "ok" }))
            .layer(cors);

        let resp = app
            .oneshot(
                http::Request::builder()
                    .uri("/api/health")
                    .header(header::ORIGIN, "https://nami.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "https://nami.example"
        );
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                .unwrap(),
            "true"
        );
        let exposed = resp
            .headers()
            .get(header::ACCESS_CONTROL_EXPOSE_HEADERS)
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(exposed.contains("x-request-id"));
        assert!(exposed.contains("x-error-code"));
    }

    #[tokio::test]
    async fn middleware_generates_request_id_and_logs_on_early_drop() {
        let captured: Arc<Mutex<Vec<Map<String, Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_mw = captured.clone();

        let app = Router::new()
            .route(
                "/api/scenarios/run-stream",
                post(|| async move {
                    let (tx, rx) = sse_channel();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        drop(tx);
                    });
                    sse_response_from_rx(rx)
                }),
            )
            .layer(from_fn(move |req, next| {
                let sink = captured_mw.clone();
                async move {
                    request_context_middleware_with_logger(
                        req,
                        next,
                        move |ctx, method, path, status, latency_ms| {
                            sink.lock().unwrap().push(build_access_log_payload(
                                ctx, method, path, status, latency_ms,
                            ));
                        },
                    )
                    .await
                }
            }));

        let resp = app
            .oneshot(
                http::Request::builder()
                    .method(Method::POST)
                    .uri("/api/scenarios/run-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let generated_id = resp
            .headers()
            .get(REQUEST_ID_HEADER)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(generated_id.len(), 32);
        assert!(!generated_id.contains('-'));

        // Drop response body without draining -> Drop guard still emits once.
        drop(resp);
        let logs = captured.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["request_id"], generated_id);
        assert_eq!(logs[0]["status"], 200);
    }

    #[tokio::test]
    async fn compression_and_request_context_work_in_both_layer_orders() {
        let large_json = "a".repeat(2048);
        let large_a = large_json.clone();
        let large_b = large_json;

        // Order 1: compression outer, request_context inner.
        let app_outer_gzip = Router::new()
            .route("/api/small", get(|| async { "hi" }))
            .route("/api/large", get(move || async move { large_a.clone() }))
            .layer(from_fn(request_context_middleware))
            .layer(build_sse_aware_compression_layer());

        // Order 2: request_context outer, compression inner.
        let app_outer_ctx = Router::new()
            .route("/api/small", get(|| async { "hi" }))
            .route("/api/large", get(move || async move { large_b.clone() }))
            .layer(build_sse_aware_compression_layer())
            .layer(from_fn(request_context_middleware));

        for app in [app_outer_gzip, app_outer_ctx] {
            let small = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .uri("/api/small")
                        .header(header::ACCEPT_ENCODING, "gzip")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(small.headers().get(header::CONTENT_ENCODING).is_none());
            assert!(small.headers().get(REQUEST_ID_HEADER).is_some());

            let large = app
                .oneshot(
                    http::Request::builder()
                        .uri("/api/large")
                        .header(header::ACCEPT_ENCODING, "gzip")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                large
                    .headers()
                    .get(header::CONTENT_ENCODING)
                    .map(|v| v.to_str().unwrap()),
                Some("gzip")
            );
            assert!(large.headers().get(REQUEST_ID_HEADER).is_some());
        }
    }

    #[tokio::test]
    async fn cors_wildcard_disables_credentials_and_handles_preflight() {
        let cors = build_cors_layer(&["*".to_string()]).unwrap();
        let app = Router::new()
            .route("/api/health", get(|| async { "ok" }))
            .layer(cors);

        let preflight = app
            .oneshot(
                http::Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/health")
                    .header(header::ORIGIN, "https://client.example")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .header(
                        header::ACCESS_CONTROL_REQUEST_HEADERS,
                        "content-type,x-request-id",
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(preflight.status(), StatusCode::OK);
        assert_eq!(
            preflight
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "*"
        );
        assert!(
            preflight
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                .is_none(),
            "wildcard CORS must never emit Access-Control-Allow-Credentials"
        );
    }

    #[tokio::test]
    async fn ipv6_canonicalization_sanitized_request_id_and_permissions_policy() {
        // IPv6 /64 aggregation: distinct host addresses inside one /64 map to one bucket.
        let mut h1 = HeaderMap::new();
        h1.insert(
            "x-forwarded-for",
            HeaderValue::from_static("2606:4700:4700:1234::1"),
        );
        let mut h2 = HeaderMap::new();
        h2.insert(
            "x-forwarded-for",
            HeaderValue::from_static("2606:4700:4700:1234::9999"),
        );
        assert_eq!(
            client_ip_from_headers(&h1, None),
            "2606:4700:4700:1234::/64"
        );
        assert_eq!(
            client_ip_from_headers(&h1, None),
            client_ip_from_headers(&h2, None)
        );
        // IPv4-mapped IPv6 normalizes to bare IPv4.
        let mut h3 = HeaderMap::new();
        h3.insert(
            "x-forwarded-for",
            HeaderValue::from_static("::ffff:8.8.8.8"),
        );
        assert_eq!(client_ip_from_headers(&h3, None), "8.8.8.8");

        // Middleware replaces oversized / invalid X-Request-ID and emits fixed Permissions-Policy
        // plus HSTS only when the rightmost X-Forwarded-Proto hop is https.
        let app = Router::new()
            .route("/api/ping", get(|| async { "ok" }))
            .layer(from_fn(|req, next| {
                request_context_middleware_with_logger(req, next, |_, _, _, _, _| {})
            }));

        let bad_id = "x".repeat(80);
        let resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/api/ping")
                    .header(REQUEST_ID_HEADER, &bad_id)
                    .header("x-forwarded-proto", "https, http")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let echoed = resp
            .headers()
            .get(REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert_ne!(echoed, bad_id);
        assert_eq!(echoed.len(), 32);
        assert_eq!(
            resp.headers()
                .get("permissions-policy")
                .and_then(|v| v.to_str().ok()),
            Some("camera=(), microphone=(), geolocation=()")
        );
        // Rightmost proto is http -> no HSTS even though attacker prepended https.
        assert!(resp
            .headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .is_none());

        let https_resp = app
            .oneshot(
                http::Request::builder()
                    .uri("/api/ping")
                    .header("x-forwarded-proto", "http, https")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(https_resp
            .headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .is_some());
    }
}
