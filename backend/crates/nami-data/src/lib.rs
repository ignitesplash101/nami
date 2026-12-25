pub mod analogs;
pub mod crypto;
pub mod curated_store;
pub mod firestore;
pub mod fred;
pub mod fx;
pub mod gcp_auth;
pub mod gcs_cache;
pub mod market;
pub mod marking;
pub mod mof_jgb;
pub mod personal_wealth_store;
pub mod reconcile;
pub mod splits;
pub mod valuation;
pub mod warm_cache;

pub use analogs::{fetch_event_returns, fetch_event_returns_matrix};
pub use crypto::{is_encrypted_envelope, FieldCipher};
pub use curated_store::{
    failed_run_object_path, latest_manifest_object_path, slice_curated_factor_returns_with_history,
    snapshot_object_path, GcsCuratedFactorStore, InMemoryCuratedFactorStore,
    ARTIFACT_DISPLAY_FX_RATES, ARTIFACT_EVENT_RETURNS_MATRIX, ARTIFACT_FACTOR_COV_156W,
    ARTIFACT_FACTOR_PRICES_WEEKLY, ARTIFACT_FACTOR_RETURNS_WEEKLY, ARTIFACT_MACRO_CURVES_FRED,
    ARTIFACT_MACRO_CURVES_JGB, ARTIFACT_MANIFEST, ARTIFACT_ORTHOGONAL_DIAGNOSTICS,
    ARTIFACT_REGIME_INDICATORS,
};
pub use firestore::{
    firestore_fields_to_json, firestore_value_to_json, json_to_firestore_fields,
    json_to_firestore_value, to_list_item, FirestoreRestStore, InMemoryFirestoreStore, BATCH_LIMIT,
    MAX_FIRESTORE_DOC_BYTES,
};
pub use fred::{
    fetch_fred_macro_curves, parse_fred_csv, FRED_CSV_BASE_URL, FRED_MACRO_SERIES,
    FRED_MAX_CONCURRENCY, FRED_REQUEST_TIMEOUT_SECONDS,
};
pub use fx::{
    convert_weekly_returns_to_usd, cross_fx_rate, currency_for_ticker, fx_pair_for_currency,
    major_currency, minor_unit_scale, resolve_quote_units, SUPPORTED_CURRENCIES,
};
pub use gcp_auth::{create_service_account_jwt, GcpAuthProvider, StaticTokenProvider};
pub use gcs_cache::{GcsJsonCache, InMemoryCache};
pub use market::{YahooMarketData, MARKET_CACHE_PREFIX, MARKET_CACHE_TTL_HOURS};
pub use marking::{
    fetch_fx_to_usd, fetch_marks, mark_book, mark_positions, FX_LOOKBACK_DAYS, MARK_LOOKBACK_DAYS,
    MAX_STALENESS_DAYS,
};
pub use mof_jgb::{
    fetch_mof_jgb_curves, parse_mof_jgb_csv, MOF_JGB_CURRENT_URL, MOF_JGB_HISTORICAL_URL,
    MOF_JGB_SERIES,
};
pub use personal_wealth_store::FileBackedPersistenceStore;
pub use reconcile::{
    parse_delimited_import, reconcile_positions, reconcile_positions_with_catalog, ReconcileOptions,
};
pub use splits::{restate_for_splits, units_recorded_on, UNADJUSTED_AS_OF_DATE};
pub use valuation::{evaluate_positions_mtm, MtmOptions, PositionContext};
pub use warm_cache::{
    cacheable_event_matrix, demean_factor_history, fetch_factor_returns,
    fetch_factor_returns_with_history, fetch_regime_indicators, healthy_event_matrix,
    select_vintage_factors, transient_hole_events, SourcedFactorReturns, WarmCache,
    CURATED_MANIFEST_TTL_ERROR_SECONDS, CURATED_MANIFEST_TTL_FRESH_SECONDS,
    CURATED_MANIFEST_TTL_STALE_SECONDS, DEFAULT_MIN_COMPLETE_HISTORY_ROWS, DISPLAY_FX_CURRENCIES,
    EVENT_MATRIX_CACHE_PREFIX, EVENT_MATRIX_CACHE_TTL_HOURS, REGIME_INDICATOR_TICKERS,
};

/// RFC 3986 percent-encoding for a single URL path segment or query parameter value
/// (e.g., encodes `/` as `%2F`, `^` as `%5E`, `=` as `%3D`, `+` as `%2B`).
pub(crate) fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Default cap for standard REST / market-data / OAuth HTTP response bodies (8 MiB).
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Higher cap for curated multi-decade factor archive matrices in object storage (32 MiB).
pub(crate) const MAX_CURATED_ARTIFACT_BYTES: usize = 32 * 1024 * 1024;

/// Stream a `reqwest::Response` into memory up to `max_bytes`, aborting early if the
/// server returns a larger payload (prevents OOM on 512 MiB service containers).
pub(crate) async fn read_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> std::result::Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "Upstream response body ({len} bytes) exceeds limit of {max_bytes} bytes"
            ));
        }
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("response stream error: {}", e.without_url()))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "Upstream response body exceeded limit of {max_bytes} bytes"
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Stream a `reqwest::Response` as UTF-8 text up to `max_bytes`.
pub(crate) async fn read_text_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    let bytes = read_bytes_limited(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Validate a cache key or document ID segment against path traversal (`.`, `..`,
/// `/`, `\`, `?`, `#`), reserved `__.*__` names, whitespace/control chars, and
/// excessive length.
pub fn validate_document_id(id: &str) -> nami_core::errors::Result<()> {
    if id.is_empty() || id.len() > 128 {
        return Err(nami_core::errors::NamiError::Validation(
            "Invalid document identifier.".to_string(),
        ));
    }
    if id == "."
        || id == ".."
        || (id.starts_with("__") && id.ends_with("__"))
        || id.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%' | b'\'' | b'"')
        })
    {
        return Err(nami_core::errors::NamiError::Validation(
            "Invalid document identifier.".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_market;

#[cfg(test)]
pub(crate) mod test_http {
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Arc;

    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    #[derive(Debug, Clone)]
    pub struct MockRequest {
        pub method: String,
        pub path: String,
        pub headers: HashMap<String, String>,
        pub body: String,
    }

    #[derive(Debug, Clone)]
    pub struct MockResponse {
        pub status: u16,
        pub content_type: String,
        pub body: String,
    }

    impl MockResponse {
        pub fn json(status: u16, val: Value) -> Self {
            Self {
                status,
                content_type: "application/json".to_string(),
                body: serde_json::to_string(&val).expect("serialize mock json"),
            }
        }

        pub fn text(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                content_type: "text/plain".to_string(),
                body: body.into(),
            }
        }
    }

    pub struct MockServer {
        addr: SocketAddr,
        handle: JoinHandle<()>,
    }

    impl MockServer {
        pub async fn start<F>(handler: F) -> Self
        where
            F: Fn(MockRequest) -> MockResponse + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock listener");
            let addr = listener.local_addr().expect("mock local_addr");
            let handler = Arc::new(handler);

            let handle = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let h = handler.clone();
                    tokio::spawn(async move {
                        let _ = handle_connection(stream, h).await;
                    });
                }
            });

            Self { addr, handle }
        }

        pub fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn handle_connection<F>(mut stream: TcpStream, handler: Arc<F>) -> std::io::Result<()>
    where
        F: Fn(MockRequest) -> MockResponse + Send + Sync + 'static,
    {
        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0_u8; 2048];
        let header_end = loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };

        let header_str = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = header_str.split("\r\n");
        let request_line = lines.next().unwrap_or("");
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_string();
        let path = parts.next().unwrap_or("/").to_string();

        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let content_len: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let body_start = header_end + 4;
        while buf.len() < body_start + content_len {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let body_end = (body_start + content_len).min(buf.len());
        let body = String::from_utf8_lossy(&buf[body_start..body_end]).to_string();

        let resp = handler(MockRequest {
            method,
            path,
            headers,
            body,
        });

        let reason = match resp.status {
            200 => "OK",
            204 => "No Content",
            400 => "Bad Request",
            404 => "Not Found",
            409 => "Conflict",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Status",
        };
        let wire = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp.status,
            reason,
            resp.content_type,
            resp.body.len(),
            resp.body
        );
        stream.write_all(wire.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(())
    }
}
