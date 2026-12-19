use std::env;
use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::response::Response;
use axum::routing::{on, MethodFilter};
use axum::Router;
use http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderValue, Method, StatusCode};

const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CACHE_ROOT_STATIC: &str = "public, max-age=3600";
const CACHE_INDEX: &str = "no-cache";

/// Configuration for serving the Vite SPA build directory.
#[derive(Debug, Clone)]
pub struct SpaConfig {
    pub dist_dir: PathBuf,
}

impl SpaConfig {
    pub fn new(dist_dir: PathBuf) -> Self {
        Self { dist_dir }
    }

    /// Auto-locate the compiled SPA directory across local dev and container layouts.
    pub fn detect() -> Self {
        if let Ok(explicit) = env::var("FRONTEND_DIST") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return Self::new(PathBuf::from(trimmed));
            }
        }
        for candidate in [
            Path::new("frontend/dist"),
            Path::new("../frontend/dist"),
            Path::new("/app/frontend/dist"),
        ] {
            if candidate.exists() {
                return Self::new(candidate.to_path_buf());
            }
        }
        Self::new(PathBuf::from("frontend/dist"))
    }
}

impl Default for SpaConfig {
    fn default() -> Self {
        Self::detect()
    }
}

/// Map static asset file extensions to canonical MIME types.
pub fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("xml") => "application/xml; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Resolve `rel_path` strictly inside `base_dir`, rejecting traversal (`..`),
/// NUL/backslash injection, symlinks escaping `base_dir`, and non-files.
pub fn resolve_safe_file(base_dir: &Path, rel_path: &str) -> Option<PathBuf> {
    let cleaned = rel_path.trim_start_matches('/');
    if cleaned.is_empty() || cleaned.contains('\0') || cleaned.contains('\\') {
        return None;
    }

    let rel = Path::new(cleaned);
    let mut has_component = false;
    for component in rel.components() {
        match component {
            Component::Normal(_) => has_component = true,
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return None;
            }
        }
    }
    if !has_component {
        return None;
    }

    let canonical_base = std::fs::canonicalize(base_dir).ok()?;
    let candidate = canonical_base.join(rel);
    let canonical_candidate = std::fs::canonicalize(&candidate).ok()?;

    if canonical_candidate.starts_with(&canonical_base) && canonical_candidate.is_file() {
        Some(canonical_candidate)
    } else {
        None
    }
}

/// Async equivalent of [`resolve_safe_file`] so request handlers avoid blocking Tokio workers.
async fn resolve_safe_file_async(base_dir: &Path, raw_rel: &str) -> Option<PathBuf> {
    if raw_rel.contains('\0') || raw_rel.contains('\\') {
        return None;
    }
    let trimmed = raw_rel.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let rel = Path::new(trimmed);
    let mut has_component = false;
    for component in rel.components() {
        match component {
            Component::Normal(_) => has_component = true,
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => return None,
        }
    }
    if !has_component {
        return None;
    }

    let canonical_base = tokio::fs::canonicalize(base_dir).await.ok()?;
    let candidate = canonical_base.join(rel);
    let canonical_candidate = tokio::fs::canonicalize(&candidate).await.ok()?;
    let meta = tokio::fs::metadata(&canonical_candidate).await.ok()?;

    if canonical_candidate.starts_with(&canonical_base) && meta.is_file() {
        Some(canonical_candidate)
    } else {
        None
    }
}

const SPA_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com data:; img-src 'self' data: blob:; connect-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

fn json_not_found(detail: &str, method: &Method) -> Response {
    let payload = serde_json::json!({ "detail": detail }).to_string();
    let len = payload.len();
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(payload)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(len_header) = HeaderValue::from_str(&len.to_string()) {
        response.headers_mut().insert(CONTENT_LENGTH, len_header);
    }
    response
}

async fn file_response(path: &Path, cache_control: &'static str, method: &Method) -> Response {
    let mime = mime_type_for_path(path);
    if *method == Method::HEAD {
        let Ok(meta) = tokio::fs::metadata(path).await else {
            return json_not_found("Not found", method);
        };
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::OK;
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(mime));
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
        if mime.starts_with("text/html") {
            response.headers_mut().insert(
                http::header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(SPA_CONTENT_SECURITY_POLICY),
            );
            response.headers_mut().insert(
                http::HeaderName::from_static("cross-origin-opener-policy"),
                HeaderValue::from_static("same-origin"),
            );
        }
        if let Ok(len_header) = HeaderValue::from_str(&meta.len().to_string()) {
            response.headers_mut().insert(CONTENT_LENGTH, len_header);
        }
        return response;
    }

    let Ok(bytes) = tokio::fs::read(path).await else {
        return json_not_found("Not found", method);
    };
    let len = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    if mime.starts_with("text/html") {
        response.headers_mut().insert(
            http::header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SPA_CONTENT_SECURITY_POLICY),
        );
        response.headers_mut().insert(
            http::HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        );
    }
    if let Ok(len_header) = HeaderValue::from_str(&len.to_string()) {
        response.headers_mut().insert(CONTENT_LENGTH, len_header);
    }
    response
}

/// Serve hashed Vite assets under `/assets/{*path}` with year-long immutable caching.
pub async fn serve_asset(
    State(config): State<SpaConfig>,
    method: Method,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let assets_dir = config.dist_dir.join("assets");
    match resolve_safe_file_async(&assets_dir, &path).await {
        Some(file) => file_response(&file, CACHE_IMMUTABLE, &method).await,
        None => json_not_found("Not found", &method),
    }
}

/// SPA fallback for `GET`/`HEAD` on `/` and `/{*path}`.
pub async fn spa_fallback(
    State(config): State<SpaConfig>,
    method: Method,
    path: Option<AxumPath<String>>,
) -> Response {
    let raw_path = path.map(|AxumPath(p)| p).unwrap_or_default();
    let trimmed = raw_path.trim_start_matches('/');

    // 1. Unknown API, MCP, OAuth, and well-known routes must return honest JSON 404s,
    // never masked HTML 200s.
    if trimmed == "api"
        || trimmed.starts_with("api/")
        || trimmed == "mcp"
        || trimmed.starts_with("mcp/")
        || trimmed == "oauth"
        || trimmed.starts_with("oauth/")
        || trimmed == ".well-known"
        || trimmed.starts_with(".well-known/")
    {
        return json_not_found("Not found", &method);
    }

    // 2. Missing frontend build surfaces an explicit 404.
    let index = config.dist_dir.join("index.html");
    let index_exists = tokio::fs::metadata(&index).await.is_ok_and(|m| m.is_file());
    if !index_exists {
        return json_not_found("Frontend build not found.", &method);
    }

    // 3. Non-empty path (excluding `index.html`, which must always use `no-cache`) resolving
    // safely inside `dist_dir` serves static root files (1h cache).
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("index.html") {
        if let Some(file) = resolve_safe_file_async(&config.dist_dir, trimmed).await {
            return file_response(&file, CACHE_ROOT_STATIC, &method).await;
        }
    }

    // 4. All other client routes fall back to `index.html` with `no-cache`.
    file_response(&index, CACHE_INDEX, &method).await
}

/// Convenience router mounting `/assets/{*path}`, `/`, and `/{*path}` for `GET` and `HEAD`.
pub fn spa_router(config: SpaConfig) -> Router {
    let get_or_head = MethodFilter::GET.or(MethodFilter::HEAD);
    Router::new()
        .route("/assets/{*path}", on(get_or_head, serve_asset))
        .route("/", on(get_or_head, spa_fallback))
        .route("/{*path}", on(get_or_head, spa_fallback))
        .with_state(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use serde_json::Value;
    use tower::ServiceExt;
    use uuid::Uuid;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nami-spa-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn build_fixture() -> (TempDirGuard, PathBuf) {
        let root = TempDirGuard::new();
        let dist = root.0.join("dist");
        let assets = dist.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(
            dist.join("index.html"),
            "<!doctype html><html><body>nami</body></html>",
        )
        .unwrap();
        std::fs::write(dist.join("favicon.ico"), b"ICO").unwrap();
        std::fs::write(dist.join("robots.txt"), "User-agent: *\n").unwrap();
        std::fs::write(assets.join("app.abc123.js"), "console.log('nami');").unwrap();
        std::fs::write(assets.join("app.abc123.css"), "body{margin:0}").unwrap();
        std::fs::write(assets.join("logo.svg"), "<svg></svg>").unwrap();
        std::fs::write(root.0.join("secret.txt"), "top-secret-outside-dist").unwrap();
        (root, dist)
    }

    #[tokio::test]
    async fn api_paths_return_json_404_instead_of_spa_shell() {
        let (_guard, dist) = build_fixture();
        let app = spa_router(SpaConfig::new(dist));

        for uri in ["/api", "/api/nonexistent", "/api/v1/anything"] {
            let resp = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "uri={uri}");
            assert_eq!(
                resp.headers().get(CONTENT_TYPE).unwrap(),
                "application/json"
            );
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 1024).await.unwrap()).unwrap();
            assert_eq!(body, serde_json::json!({"detail": "Not found"}));
        }
    }

    #[tokio::test]
    async fn assets_serve_immutable_cache_control_proper_mime_and_head() {
        let (_guard, dist) = build_fixture();
        let app = spa_router(SpaConfig::new(dist));

        let js_resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/assets/app.abc123.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(js_resp.status(), StatusCode::OK);
        assert_eq!(
            js_resp.headers().get(CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            js_resp.headers().get(CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        let body = to_bytes(js_resp.into_body(), 4096).await.unwrap();
        assert_eq!(&body[..], b"console.log('nami');");

        let css_resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/assets/app.abc123.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            css_resp.headers().get(CONTENT_TYPE).unwrap(),
            "text/css; charset=utf-8"
        );

        // HEAD returns headers + Content-Length and empty body.
        let head_resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method(Method::HEAD)
                    .uri("/assets/logo.svg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp.headers().get(CONTENT_TYPE).unwrap(),
            "image/svg+xml"
        );
        assert_eq!(head_resp.headers().get(CONTENT_LENGTH).unwrap(), "11");
        assert!(to_bytes(head_resp.into_body(), 4096)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn root_static_files_and_spa_index_fallback_and_head_support() {
        let (_guard, dist) = build_fixture();
        let app = spa_router(SpaConfig::new(dist));

        // Root static file (favicon.ico) -> 1h cache.
        let fav = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/favicon.ico")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fav.status(), StatusCode::OK);
        assert_eq!(
            fav.headers().get(CACHE_CONTROL).unwrap(),
            "public, max-age=3600"
        );
        assert_eq!(fav.headers().get(CONTENT_TYPE).unwrap(), "image/x-icon");

        // `/` and nested client route -> index.html with no-cache.
        for uri in ["/", "/saved/123", "/stress-pack"] {
            let resp = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "uri={uri}");
            assert_eq!(resp.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
            assert_eq!(
                resp.headers().get(CONTENT_TYPE).unwrap(),
                "text/html; charset=utf-8"
            );
            let bytes = to_bytes(resp.into_body(), 4096).await.unwrap();
            assert!(std::str::from_utf8(&bytes).unwrap().contains("nami"));
        }

        // HEAD on `/` (uptime monitors probe root with HEAD).
        let head_root = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method(Method::HEAD)
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(head_root.status(), StatusCode::OK);
        assert_eq!(head_root.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
        assert!(to_bytes(head_root.into_body(), 4096)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn path_traversal_is_rejected_and_missing_build_returns_404() {
        let (_guard, dist) = build_fixture();
        assert!(resolve_safe_file(&dist, "../secret.txt").is_none());
        assert!(resolve_safe_file(&dist.join("assets"), "../index.html").is_none());
        assert!(resolve_safe_file(&dist.join("assets"), "../../secret.txt").is_none());
        assert!(resolve_safe_file(&dist, "/etc/passwd").is_none());
        assert!(resolve_safe_file(&dist, "a\\..\\secret.txt").is_none());

        let app = spa_router(SpaConfig::new(dist.clone()));
        let asset_escape = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/assets/%2e%2e/index.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset_escape.status(), StatusCode::NOT_FOUND);

        // Traversal on SPA fallback never leaks `secret.txt`.
        let fallback_escape = app
            .oneshot(
                http::Request::builder()
                    .uri("/%2e%2e/secret.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = to_bytes(fallback_escape.into_body(), 4096).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("top-secret-outside-dist"));

        // Missing frontend build directory -> 404 JSON.
        let missing_dir = TempDirGuard::new();
        let missing_app = spa_router(SpaConfig::new(missing_dir.0.join("no-dist")));
        let missing_resp = missing_app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
        let body: Value =
            serde_json::from_slice(&to_bytes(missing_resp.into_body(), 1024).await.unwrap())
                .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"detail": "Frontend build not found."})
        );
    }

    #[test]
    fn mime_types_cover_all_required_extensions() {
        assert_eq!(
            mime_type_for_path(Path::new("a.js")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("a.css")),
            "text/css; charset=utf-8"
        );
        assert_eq!(mime_type_for_path(Path::new("a.svg")), "image/svg+xml");
        assert_eq!(mime_type_for_path(Path::new("a.png")), "image/png");
        assert_eq!(mime_type_for_path(Path::new("a.ico")), "image/x-icon");
        assert_eq!(mime_type_for_path(Path::new("a.woff2")), "font/woff2");
        assert_eq!(
            mime_type_for_path(Path::new("a.json")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("site.webmanifest")),
            "application/manifest+json; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("robots.txt")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("index.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("app.js.map")),
            "application/json; charset=utf-8"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escaping_dist_dir_is_rejected() {
        let (guard, dist) = build_fixture();
        let outside = guard.0.join("secret.txt");
        let link = dist.join("assets").join("escape.js");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(resolve_safe_file(&dist.join("assets"), "escape.js").is_none());

        let app = spa_router(SpaConfig::new(dist));
        let resp = app
            .oneshot(
                http::Request::builder()
                    .uri("/assets/escape.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn head_on_unknown_api_returns_404_with_empty_body() {
        let (_guard, dist) = build_fixture();
        let app = spa_router(SpaConfig::new(dist));
        let resp = app
            .oneshot(
                http::Request::builder()
                    .method(Method::HEAD)
                    .uri("/api/does-not-exist")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            resp.headers().get(CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert!(to_bytes(resp.into_body(), 1024).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn index_html_sets_no_cache_strict_csp_and_coop() {
        let (_guard, dist) = build_fixture();
        let app = spa_router(SpaConfig::new(dist));
        for uri in ["/", "/index.html", "/deep/client/route"] {
            let resp = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "uri={uri}");
            assert_eq!(
                resp.headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-cache"),
                "uri={uri} must never be cached as static asset"
            );
            let csp = resp
                .headers()
                .get("content-security-policy")
                .and_then(|v| v.to_str().ok())
                .expect("CSP header on SPA shell");
            assert!(csp.contains("script-src 'self'"));
            assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
            assert!(csp.contains("frame-ancestors 'none'"));
            assert_eq!(
                resp.headers()
                    .get("cross-origin-opener-policy")
                    .and_then(|v| v.to_str().ok()),
                Some("same-origin")
            );
        }
    }
}
