//! Vertex AI Gemini REST streaming transport (`streamGenerateContent?alt=sse`),
//! grounding citation extraction, and high-level [`GeminiService`] call wrappers.
//!
//! Call 1 (`select_analogs`): structured JSON output, no grounding tools.
//! Call 2a (`grounded_narrative`): plain text, Google Search grounding, no schema.
//! Call 2b (`extract_structured_shocks`): structured JSON output, no grounding tools.
//!
//! Splitting 2a and 2b prevents the model failure mode where `responseSchema` is
//! honored while Google Search is skipped, leaving grounding metadata empty.

use std::collections::HashSet;
use std::fmt::Display;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::NaiveDate;
use futures_util::{Stream, StreamExt};
use indexmap::IndexMap;
use rand::Rng;
use serde_json::{json, Map, Value};

use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::events::EventSummary;
use nami_core::matrix::FactorEnvelope;
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{
    AnalogEventReturns, AnalogSelectionOutput, Citation, DecompositionOutput, FactorShock,
    HorizonMacroProposalOutput, RollingEnvelopeRow, ShockEditPatch, ShockProposalOutput,
};
use nami_core::traits::{
    AccessTokenProvider, GeminiTransport, GenerateContentRequest, GenerateContentResponse,
    GroundingWebChunk, UsageTokens,
};
use nami_core::universe::FactorPromptDescription;

use crate::prompts::{
    analog_grounded_narrative_prompt, analog_selection_prompt_for_events, analog_selection_schema,
    decomposition_prompt, decomposition_schema, format_analog_grounded_narrative_user_message,
    format_analog_selection_user_message, format_decomposition_user_message,
    format_grounded_narrative_user_message, format_horizon_grounded_narrative_user_message,
    format_horizon_macro_user_message, format_shock_edit_user_message,
    format_shock_extraction_user_message, grounded_narrative_prompt, horizon_macro_proposal_prompt,
    horizon_macro_proposal_schema, shock_edit_prompt, shock_edit_schema, shock_extraction_prompt,
    shock_proposal_schema,
};

/// Per-chunk / header liveness timeout on Vertex AI streaming calls (seconds).
pub const GEMINI_CALL_TIMEOUT_SECS: u64 = 120;

/// Base backoff delays in milliseconds before retries (3 total attempts).
pub const GEMINI_RETRY_DELAYS_MS: [u64; 2] = [800, 2000];

/// Coarse call classifier for telemetry, read off the request shape.
///
/// Matches Python `call_shape`: `grounded` (Google Search, takes precedence),
/// `structured` (`response_schema`, no tools), or `plain` (neither).
pub fn call_shape(req: &GenerateContentRequest) -> &'static str {
    if req.use_google_search {
        "grounded"
    } else if req.response_schema.is_some() {
        "structured"
    } else {
        "plain"
    }
}

/// Build the Vertex AI regional/global base host URL (without trailing slash).
pub fn vertex_base_url(location: &str) -> String {
    match location {
        "global" => "https://aiplatform.googleapis.com".to_string(),
        "us" | "eu" => format!("https://aiplatform.{location}.rep.googleapis.com"),
        other => format!("https://{other}-aiplatform.googleapis.com"),
    }
}

/// Build the full Vertex AI `:streamGenerateContent?alt=sse` endpoint URL.
pub fn vertex_stream_generate_url(project: &str, location: &str, model: &str) -> String {
    format!(
        "{}/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:streamGenerateContent?alt=sse",
        vertex_base_url(location)
    )
}

/// Construct the Vertex AI REST v1 JSON request payload.
///
/// Deliberately omits deprecated sampling parameters (`temperature`, `topP`, `topK`).
pub fn build_vertex_request_body(req: &GenerateContentRequest) -> Value {
    let mut body = Map::new();
    body.insert(
        "contents".to_string(),
        json!([
            {
                "role": "user",
                "parts": [{ "text": req.user_message }],
            }
        ]),
    );

    if !req.system_instruction.is_empty() {
        body.insert(
            "systemInstruction".to_string(),
            json!({
                "parts": [{ "text": req.system_instruction }],
            }),
        );
    }

    if req.use_google_search {
        body.insert("tools".to_string(), json!([{ "googleSearch": {} }]));
    }

    let mut gen_cfg = Map::new();
    if let Some(schema) = &req.response_schema {
        gen_cfg.insert(
            "responseMimeType".to_string(),
            Value::String("application/json".to_string()),
        );
        gen_cfg.insert("responseSchema".to_string(), schema.clone());
    }
    if let Some(level) = &req.thinking_level {
        if !level.is_empty() {
            gen_cfg.insert(
                "thinkingConfig".to_string(),
                json!({ "thinkingLevel": level }),
            );
        }
    }
    if let Some(max_out) = req.max_output_tokens {
        if max_out > 0 {
            gen_cfg.insert("maxOutputTokens".to_string(), json!(max_out));
        }
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".to_string(), Value::Object(gen_cfg));
    }

    Value::Object(body)
}

/// True for HTTP status codes eligible for retry on Vertex AI calls.
pub fn is_transient_http_code(code: u16) -> bool {
    matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
}

/// True for canonical gRPC status strings eligible for retry on Vertex AI calls.
pub fn is_transient_grpc_status(status: &str) -> bool {
    matches!(
        status,
        "UNAVAILABLE" | "DEADLINE_EXCEEDED" | "INTERNAL" | "RESOURCE_EXHAUSTED"
    )
}

#[derive(Debug, Clone)]
struct AttemptError {
    is_timeout: bool,
    is_transient: bool,
    kind: String,
    message: String,
    /// Tokens the model had already reported when the attempt broke off; they are billed.
    usage: UsageTokens,
}

impl AttemptError {
    fn timeout(timeout_secs: u64, detail: impl Into<String>) -> Self {
        Self {
            is_timeout: true,
            is_transient: true,
            kind: "Timeout".to_string(),
            message: format!("timed out after {timeout_secs}s: {}", detail.into()),
            usage: UsageTokens::default(),
        }
    }

    fn transport(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            is_timeout: false,
            is_transient: true,
            kind: kind.into(),
            message: message.into(),
            usage: UsageTokens::default(),
        }
    }

    fn into_nami_error(self, timeout_secs: u64) -> NamiError {
        if self.is_timeout {
            NamiError::GeminiTransient(format!(
                "Gemini request timed out after {timeout_secs}s — the model call was cut off; retry."
            ))
        } else if self.is_transient {
            NamiError::GeminiTransient(format!(
                "Gemini service connection interrupted ({}); please retry.",
                self.kind
            ))
        } else {
            tracing::error!(kind = %self.kind, detail = %self.message, "Model inference non-retryable request failure");
            NamiError::Internal(format!(
                "Model inference request failed ({}); check server logs for details.",
                self.kind
            ))
        }
    }
}

fn classify_vertex_error(
    http_code: Option<u16>,
    grpc_status: Option<&str>,
    message: String,
) -> AttemptError {
    // Explicit non-retryable 4xx client errors must never be retried.
    if let Some(code) = http_code {
        if matches!(code, 400 | 401 | 403 | 404) {
            let kind = grpc_status
                .map(|s| format!("HTTP {code} {s}"))
                .unwrap_or_else(|| format!("HTTP {code}"));
            return AttemptError {
                is_timeout: false,
                is_transient: false,
                kind,
                message,
                usage: UsageTokens::default(),
            };
        }
    }

    let is_timeout = http_code == Some(504) || grpc_status == Some("DEADLINE_EXCEEDED");
    let is_transient = is_timeout
        || http_code.is_some_and(is_transient_http_code)
        || grpc_status.is_some_and(is_transient_grpc_status);

    let kind = match (http_code, grpc_status) {
        (Some(c), Some(s)) => format!("HTTP {c} {s}"),
        (Some(c), None) => format!("HTTP {c}"),
        (None, Some(s)) => s.to_string(),
        (None, None) => "VertexError".to_string(),
    };

    AttemptError {
        is_timeout,
        is_transient,
        kind,
        message,
        usage: UsageTokens::default(),
    }
}

fn extract_vertex_error_fields(value: &Value) -> Option<(Option<u16>, Option<String>, String)> {
    let err_obj = if let Some(obj) = value.get("error").and_then(Value::as_object) {
        obj
    } else {
        value.as_array()?.first()?.get("error")?.as_object()?
    };

    let code = err_obj
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|c| u16::try_from(c).ok());
    let status = err_obj
        .get("status")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let message = err_obj
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Vertex AI error")
        .to_string();
    Some((code, status, message))
}

fn classify_reqwest_error(err: reqwest::Error, timeout_secs: u64) -> AttemptError {
    // The request URL names the cloud project, and this message can reach the browser.
    let err = err.without_url();
    if err.is_builder() {
        return AttemptError {
            is_timeout: false,
            is_transient: false,
            kind: "RequestBuilder".to_string(),
            message: err.to_string(),
            usage: UsageTokens::default(),
        };
    }
    if err.is_timeout() {
        return AttemptError::timeout(timeout_secs, err.to_string());
    }
    if let Some(status) = err.status() {
        return classify_vertex_error(Some(status.as_u16()), None, err.to_string());
    }
    AttemptError::transport("TransportError", err.to_string())
}

#[derive(Default)]
struct StreamAggregator {
    text_parts: Vec<String>,
    usage: UsageTokens,
    grounding_chunks: Vec<GroundingWebChunk>,
    seen_grounding: HashSet<(String, Option<String>)>,
    finish_reason: Option<String>,
    web_search_queries: Vec<String>,
    seen_queries: HashSet<String>,
}

impl StreamAggregator {
    fn ingest_chunk(&mut self, value: &Value) -> std::result::Result<(), AttemptError> {
        if let Some((code, status, msg)) = extract_vertex_error_fields(value) {
            return Err(classify_vertex_error(code, status.as_deref(), msg));
        }

        if let Some(usage) = value.get("usageMetadata").and_then(Value::as_object) {
            let prompt = usage
                .get("promptTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates = usage
                .get("candidatesTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let thinking = usage
                .get("thoughtsTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            self.usage = UsageTokens {
                tokens_in: prompt,
                tokens_out: candidates + thinking,
                thinking,
            };
        }

        // A blocked prompt gets no candidate at all, only this field.
        if let Some(reason) = value
            .get("promptFeedback")
            .and_then(|f| f.get("blockReason"))
            .and_then(Value::as_str)
        {
            self.finish_reason = Some(format!("{PROMPT_BLOCKED_PREFIX}{reason}"));
        }

        if let Some(first_candidate) = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        {
            if let Some(parts) = first_candidate
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    // Exclude internal reasoning/thought parts from response text.
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        self.text_parts.push(text.to_string());
                    }
                }
            }

            if let Some(reason) = first_candidate
                .get("finishReason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.finish_reason = Some(reason.to_string());
            }

            if let Some(gm) = first_candidate.get("groundingMetadata") {
                if let Some(queries) = gm.get("webSearchQueries").and_then(Value::as_array) {
                    for query in queries.iter().filter_map(Value::as_str) {
                        let trimmed = query.trim();
                        if !trimmed.is_empty() && self.seen_queries.insert(trimmed.to_string()) {
                            self.web_search_queries.push(trimmed.to_string());
                        }
                    }
                }
                if let Some(chunks) = gm.get("groundingChunks").and_then(Value::as_array) {
                    for gchunk in chunks {
                        let Some(web) = gchunk.get("web").and_then(Value::as_object) else {
                            continue;
                        };
                        let Some(uri) = web.get("uri").and_then(Value::as_str) else {
                            continue;
                        };
                        if uri.is_empty() {
                            continue;
                        }
                        let title = web
                            .get("title")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let key = (uri.to_string(), title.clone());
                        if self.seen_grounding.insert(key) {
                            self.grounding_chunks.push(GroundingWebChunk {
                                uri: uri.to_string(),
                                title,
                                raw: gchunk.clone(),
                            });
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn finish(self) -> GenerateContentResponse {
        let text = if self.text_parts.is_empty() {
            None
        } else {
            Some(self.text_parts.concat())
        };
        GenerateContentResponse {
            text,
            usage: self.usage,
            grounding_chunks: self.grounding_chunks,
            finish_reason: self.finish_reason,
            web_search_queries: self.web_search_queries,
        }
    }
}

fn process_sse_line(
    raw_line: &[u8],
    data_buf: &mut String,
    agg: &mut StreamAggregator,
) -> std::result::Result<(), AttemptError> {
    let trimmed_cr = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
    let line = std::str::from_utf8(trimmed_cr)
        .map_err(|e| AttemptError::transport("InvalidUtf8Stream", e.to_string()))?;

    if line.is_empty() {
        if !data_buf.is_empty() {
            let val: Value = serde_json::from_str(data_buf)
                .map_err(|e| AttemptError::transport("MalformedSseJson", e.to_string()))?;
            data_buf.clear();
            agg.ingest_chunk(&val)?;
        }
        return Ok(());
    }

    // Ignore SSE comments (`: keepalive`) and non-data control fields (`event:`, `id:`, `retry:`).
    let Some(payload) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let payload = payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(());
    }

    if !data_buf.is_empty() {
        data_buf.push('\n');
    }
    data_buf.push_str(payload);

    // Vertex AI emits one JSON object per `data:` frame; if complete JSON is present,
    // ingest immediately so consecutive `data:` frames without blank lines also work.
    if let Ok(val) = serde_json::from_str::<Value>(data_buf) {
        data_buf.clear();
        agg.ingest_chunk(&val)?;
    }

    Ok(())
}

const MAX_VERTEX_SSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_VERTEX_STREAM_WALL_SECS: u64 = 300;

async fn parse_vertex_sse_stream_attempt<S, E, F>(
    stream: S,
    chunk_timeout: Duration,
    map_stream_err: F,
) -> std::result::Result<GenerateContentResponse, AttemptError>
where
    S: Stream<Item = std::result::Result<Bytes, E>>,
    F: Fn(E) -> AttemptError,
{
    let mut agg = StreamAggregator::default();
    match read_vertex_sse_stream(stream, chunk_timeout, map_stream_err, &mut agg).await {
        Ok(()) => Ok(agg.finish()),
        Err(mut err) => {
            err.usage = agg.usage;
            Err(err)
        }
    }
}

async fn read_vertex_sse_stream<S, E, F>(
    stream: S,
    chunk_timeout: Duration,
    map_stream_err: F,
    agg: &mut StreamAggregator,
) -> std::result::Result<(), AttemptError>
where
    S: Stream<Item = std::result::Result<Bytes, E>>,
    F: Fn(E) -> AttemptError,
{
    tokio::pin!(stream);
    let timeout_secs = chunk_timeout.as_secs();
    let deadline = tokio::time::Instant::now()
        + Duration::from_secs(MAX_VERTEX_STREAM_WALL_SECS).max(chunk_timeout);
    let mut total_bytes = 0usize;
    let mut raw_buf: Vec<u8> = Vec::new();
    let mut data_buf = String::new();

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AttemptError::timeout(
                MAX_VERTEX_STREAM_WALL_SECS,
                "overall stream wall-clock deadline exceeded",
            ));
        }
        let step_timeout = chunk_timeout.min(remaining);
        let next_item = tokio::time::timeout(step_timeout, stream.next())
            .await
            .map_err(|_| AttemptError::timeout(timeout_secs, "stream chunk liveness timeout"))?;

        match next_item {
            None => break,
            Some(Err(err)) => return Err(map_stream_err(err)),
            Some(Ok(chunk)) => {
                total_bytes = total_bytes.saturating_add(chunk.len());
                if total_bytes > MAX_VERTEX_SSE_BYTES
                    || raw_buf.len().saturating_add(chunk.len()) > MAX_VERTEX_SSE_BYTES
                    || data_buf.len() > MAX_VERTEX_SSE_BYTES
                {
                    return Err(AttemptError::transport(
                        "StreamOversized",
                        format!("Model SSE stream exceeded {MAX_VERTEX_SSE_BYTES} byte limit"),
                    ));
                }
                raw_buf.extend_from_slice(&chunk);
                let mut start = 0usize;
                while let Some(rel_nl) = raw_buf[start..].iter().position(|&b| b == b'\n') {
                    let end = start + rel_nl;
                    process_sse_line(&raw_buf[start..end], &mut data_buf, agg)?;
                    start = end + 1;
                }
                if start > 0 {
                    raw_buf.drain(..start);
                }
            }
        }
    }

    if !raw_buf.is_empty() {
        process_sse_line(&raw_buf, &mut data_buf, agg)?;
    }
    if !data_buf.is_empty() {
        let val: Value = serde_json::from_str(&data_buf)
            .map_err(|e| AttemptError::transport("TruncatedSseJson", e.to_string()))?;
        agg.ingest_chunk(&val)?;
    }

    Ok(())
}

/// Parse a Vertex AI `:streamGenerateContent?alt=sse` byte stream incrementally
/// with per-chunk liveness timeout.
///
/// Aggregates non-thought text parts, tracks the latest non-null `usageMetadata`
/// (folding thinking tokens into `tokens_out`), and deduplicates grounding web chunks
/// by `(web.uri, web.title)` preserving order.
pub async fn parse_vertex_sse_stream<S, E>(
    stream: S,
    chunk_timeout: Duration,
) -> Result<GenerateContentResponse>
where
    S: Stream<Item = std::result::Result<Bytes, E>>,
    E: Display,
{
    let timeout_secs = chunk_timeout.as_secs();
    parse_vertex_sse_stream_attempt(stream, chunk_timeout, |err| {
        AttemptError::transport("StreamError", err.to_string())
    })
    .await
    .map_err(|e| e.into_nami_error(timeout_secs))
}

fn retry_sleep_duration(base_ms: u64) -> Duration {
    if base_ms == 0 {
        return Duration::ZERO;
    }
    let jitter_ms = rand::thread_rng().gen_range(0.0..=(base_ms as f64 * 0.25));
    Duration::from_secs_f64((base_ms as f64 + jitter_ms) / 1000.0)
}

/// Low-level Vertex AI REST streaming implementation of [`GeminiTransport`].
#[derive(Clone)]
pub struct VertexGeminiTransport {
    project: String,
    location: String,
    model: String,
    token_provider: Arc<dyn AccessTokenProvider>,
    http_client: reqwest::Client,
    chunk_timeout: Duration,
    retry_delays_ms: Vec<u64>,
    base_url_override: Option<String>,
}

impl VertexGeminiTransport {
    pub fn new(
        config: &Config,
        token_provider: Arc<dyn AccessTokenProvider>,
        http_client: reqwest::Client,
    ) -> Self {
        Self {
            project: config.google_cloud_project.clone(),
            location: config.vertex_ai_location.clone(),
            model: config.vertex_model_id.clone(),
            token_provider,
            http_client,
            chunk_timeout: Duration::from_secs(GEMINI_CALL_TIMEOUT_SECS),
            retry_delays_ms: GEMINI_RETRY_DELAYS_MS.to_vec(),
            base_url_override: None,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url_override = Some(base_url.into());
        self
    }

    pub fn with_chunk_timeout(mut self, timeout: Duration) -> Self {
        self.chunk_timeout = timeout;
        self
    }

    pub fn with_retry_delays_ms(mut self, delays_ms: Vec<u64>) -> Self {
        self.retry_delays_ms = delays_ms;
        self
    }

    pub fn endpoint_url(&self) -> String {
        match &self.base_url_override {
            Some(base) => format!(
                "{}/v1/projects/{}/locations/{}/publishers/google/models/{}:streamGenerateContent?alt=sse",
                base.trim_end_matches('/'),
                self.project,
                self.location,
                self.model
            ),
            None => vertex_stream_generate_url(&self.project, &self.location, &self.model),
        }
    }

    async fn send_once(
        &self,
        url: &str,
        token: &str,
        body: &Value,
    ) -> std::result::Result<GenerateContentResponse, AttemptError> {
        let timeout_secs = self.chunk_timeout.as_secs();
        let req = self
            .http_client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("X-Server-Timeout", timeout_secs.to_string())
            .json(body);

        let resp = tokio::time::timeout(self.chunk_timeout, req.send())
            .await
            .map_err(|_| AttemptError::timeout(timeout_secs, "waiting for response headers"))?
            .map_err(|e| classify_reqwest_error(e, timeout_secs))?;

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let mut raw_bytes = Vec::new();
            let mut resp = resp;
            while let Ok(Some(chunk)) = tokio::time::timeout(self.chunk_timeout, resp.chunk())
                .await
                .map_err(|_| AttemptError::timeout(timeout_secs, "reading error body"))?
            {
                let remaining = (64 * 1024usize).saturating_sub(raw_bytes.len());
                if remaining == 0 {
                    break;
                }
                raw_bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
            let raw_body = String::from_utf8_lossy(&raw_bytes).into_owned();
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw_body) {
                if let Some((err_code, grpc_status, msg)) = extract_vertex_error_fields(&parsed) {
                    return Err(classify_vertex_error(
                        Some(code).or(err_code),
                        grpc_status.as_deref(),
                        msg,
                    ));
                }
            }
            let summary = if raw_body.trim().is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("HTTP error")
                    .to_string()
            } else {
                raw_body.trim().to_string()
            };
            return Err(classify_vertex_error(Some(code), None, summary));
        }

        parse_vertex_sse_stream_attempt(resp.bytes_stream(), self.chunk_timeout, |e| {
            classify_reqwest_error(e, timeout_secs)
        })
        .await
    }
}

#[async_trait]
impl GeminiTransport for VertexGeminiTransport {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        let url = self.endpoint_url();
        let body = build_vertex_request_body(req);
        let max_attempts = 1 + self.retry_delays_ms.len();
        let timeout_secs = self.chunk_timeout.as_secs();
        let shape = call_shape(req);
        let mut failed_usage = UsageTokens::default();

        for attempt in 0..max_attempts {
            let token = self.token_provider.access_token().await?;
            match self.send_once(&url, &token, &body).await {
                Ok(mut response) => {
                    tracing::info!(
                        shape = shape,
                        tokens_in = response.usage.tokens_in,
                        tokens_out = response.usage.tokens_out,
                        thinking = response.usage.thinking,
                        finish_reason = response.finish_reason.as_deref().unwrap_or(""),
                        grounding_chunks = response.grounding_chunks.len(),
                        web_search_queries = response.web_search_queries.len(),
                        "gemini call shape={} tokens_in={} tokens_out={} thinking={} finish_reason={} grounding_chunks={} web_search_queries={}",
                        shape,
                        response.usage.tokens_in,
                        response.usage.tokens_out,
                        response.usage.thinking,
                        response.finish_reason.as_deref().unwrap_or(""),
                        response.grounding_chunks.len(),
                        response.web_search_queries.len(),
                    );
                    response.usage.tokens_in += failed_usage.tokens_in;
                    response.usage.tokens_out += failed_usage.tokens_out;
                    response.usage.thinking += failed_usage.thinking;
                    return Ok(response);
                }
                Err(err) => {
                    failed_usage.tokens_in += err.usage.tokens_in;
                    failed_usage.tokens_out += err.usage.tokens_out;
                    failed_usage.thinking += err.usage.thinking;
                    if err.is_transient && attempt < self.retry_delays_ms.len() {
                        let sleep_dur = retry_sleep_duration(self.retry_delays_ms[attempt]);
                        tracing::warn!(
                            attempt = attempt + 1,
                            max_attempts = max_attempts,
                            kind = %err.kind,
                            delay_ms = sleep_dur.as_millis() as u64,
                            "Transient Gemini stream error (attempt {}/{}, {}): {}; retrying in {:.2}s",
                            attempt + 1,
                            max_attempts,
                            err.kind,
                            err.message,
                            sleep_dur.as_secs_f64(),
                        );
                        if !sleep_dur.is_zero() {
                            tokio::time::sleep(sleep_dur).await;
                        }
                        continue;
                    }
                    return Err(err.into_nami_error(timeout_secs));
                }
            }
        }

        unreachable!("retry loop always returns on final attempt")
    }

    async fn generate_content_single_attempt(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        let url = self.endpoint_url();
        let body = build_vertex_request_body(req);
        let timeout_secs = self.chunk_timeout.as_secs();
        let shape = call_shape(req);
        let token = self.token_provider.access_token().await?;
        match self.send_once(&url, &token, &body).await {
            Ok(response) => {
                tracing::info!(
                    shape = shape,
                    tokens_in = response.usage.tokens_in,
                    tokens_out = response.usage.tokens_out,
                    thinking = response.usage.thinking,
                    finish_reason = response.finish_reason.as_deref().unwrap_or(""),
                    grounding_chunks = response.grounding_chunks.len(),
                    web_search_queries = response.web_search_queries.len(),
                    "gemini single-attempt call shape={} tokens_in={} tokens_out={} thinking={} finish_reason={} grounding_chunks={} web_search_queries={}",
                    shape,
                    response.usage.tokens_in,
                    response.usage.tokens_out,
                    response.usage.thinking,
                    response.finish_reason.as_deref().unwrap_or(""),
                    response.grounding_chunks.len(),
                    response.web_search_queries.len(),
                );
                Ok(response)
            }
            Err(err) => Err(err.into_nami_error(timeout_secs)),
        }
    }

    async fn verify_ready(&self) -> Result<()> {
        if self.project.trim().is_empty() {
            return Err(NamiError::Config(
                "GOOGLE_CLOUD_PROJECT must be non-empty".to_string(),
            ));
        }
        if self.location.trim().is_empty() {
            return Err(NamiError::Config(
                "VERTEX_AI_LOCATION must be non-empty".to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(NamiError::Config(
                "VERTEX_MODEL_ID must be non-empty".to_string(),
            ));
        }
        self.token_provider.verify_ready().await
    }
}

/// Extract structured [`Citation`] entries from a Gemini response's grounding chunks.
///
/// Mirrors `app/llm/grounding.py::extract_citations`.
pub fn extract_citations(response: &GenerateContentResponse) -> Vec<Citation> {
    let mut citations = Vec::with_capacity(response.grounding_chunks.len());
    for chunk in &response.grounding_chunks {
        if chunk.uri.is_empty() {
            continue;
        }
        let metadata = match &chunk.raw {
            Value::Object(map) if !map.is_empty() => Some(map.clone()),
            _ => {
                let mut web = Map::new();
                web.insert("uri".to_string(), Value::String(chunk.uri.clone()));
                web.insert(
                    "title".to_string(),
                    chunk
                        .title
                        .as_ref()
                        .map(|t| Value::String(t.clone()))
                        .unwrap_or(Value::Null),
                );
                let mut outer = Map::new();
                outer.insert("web".to_string(), Value::Object(web));
                Some(outer)
            }
        };
        citations.push(Citation {
            url: chunk.uri.clone(),
            title: chunk.title.clone(),
            snippet: None,
            grounding_metadata: metadata,
        });
    }
    citations
}

/// True iff the response carries at least one valid grounding citation.
pub fn has_grounding(response: &GenerateContentResponse) -> bool {
    !extract_citations(response).is_empty()
}

pub(crate) fn is_max_tokens_finish(response: &GenerateContentResponse) -> bool {
    response
        .finish_reason
        .as_deref()
        .is_some_and(|fr| fr.eq_ignore_ascii_case("MAX_TOKENS"))
}

const PROMPT_BLOCKED_PREFIX: &str = "PROMPT_BLOCKED_";

/// Error for a reply the provider's content filters blocked or cut off. What text arrived is not
/// an answer, and asking again with the same words costs another call for the same result.
pub(crate) fn content_refusal(response: &GenerateContentResponse) -> Option<NamiError> {
    let reason = response.finish_reason.as_deref()?.to_ascii_uppercase();
    let refused = reason.starts_with(PROMPT_BLOCKED_PREFIX)
        || matches!(
            reason.as_str(),
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
        );
    refused.then(|| {
        NamiError::Validation(format!(
            "The AI model's content filter stopped this answer ({reason}), so there is no result to show. Rephrase the scenario and try again."
        ))
    })
}

fn require_json_text<'a>(response: &'a GenerateContentResponse, label: &str) -> Result<&'a str> {
    if let Some(refusal) = content_refusal(response) {
        return Err(refusal);
    }
    match response.text.as_deref() {
        Some(text) if !text.trim().is_empty() => Ok(text),
        _ if is_max_tokens_finish(response) => Err(NamiError::Unavailable(format!(
            "Gemini hit MAX_TOKENS before emitting output during {label}; please retry."
        ))),
        _ => Err(NamiError::Unavailable(format!(
            "Gemini returned an empty response during {label}; please retry."
        ))),
    }
}

fn format_json_parse_error(
    response: &GenerateContentResponse,
    label: &str,
    err: impl Display,
) -> NamiError {
    if is_max_tokens_finish(response) {
        NamiError::Unavailable(format!(
            "Failed to parse Gemini JSON during {label} (finishReason=MAX_TOKENS): {err}"
        ))
    } else {
        NamiError::Unavailable(format!("Failed to parse Gemini JSON during {label}: {err}"))
    }
}

/// Inputs for [`GeminiService::propose_shocks_with_retry`].
#[derive(Debug, Clone)]
pub struct ProposeShocksRequest<'a> {
    pub scenario_text: &'a str,
    pub portfolio: &'a Portfolio,
    pub factor_universe_descriptions: &'a [FactorPromptDescription],
    pub envelope: &'a FactorEnvelope,
    pub analog_grounded: bool,
    pub as_of_date: Option<NaiveDate>,
    pub selected_analog_events: Option<&'a [EventSummary]>,
    pub per_event_returns: Option<&'a [AnalogEventReturns]>,
    pub market_context: Option<&'a Value>,
    pub language: &'a str,
}

/// Parameters for [`GeminiService::propose_horizon_shocks_with_retry`].
pub struct ProposeHorizonShocksRequest<'a> {
    pub scenario_text: &'a str,
    pub portfolio: &'a Portfolio,
    pub horizons: &'a [(String, f64)],
    pub factor_universe_descriptions: &'a [FactorPromptDescription],
    pub rolling_envelopes: &'a IndexMap<String, Vec<RollingEnvelopeRow>>,
    pub is_backdated: bool,
    pub as_of_date: NaiveDate,
    pub market_context: Option<&'a Value>,
    pub language: &'a str,
}

/// Safety ceilings for Vertex `generationConfig.maxOutputTokens`.
///
/// Gemini reasoning models (`gemini-helium`) budget `thoughtsTokenCount` and visible
/// `candidatesTokenCount` together under `maxOutputTokens`. A 4k cap truncates
/// search-grounded reasoning with `finishReason=MAX_TOKENS` before Vertex attaches
/// `groundingChunks`; keep ceilings high enough for deep reasoning + structured JSON
/// while still bounding runaway loops.
const MAX_OUTPUT_TOKENS_ANALOG_SELECTION: u32 = 16_384;
const MAX_OUTPUT_TOKENS_DECOMPOSITION: u32 = 16_384;
const MAX_OUTPUT_TOKENS_SHOCK_EDIT: u32 = 16_384;
const MAX_OUTPUT_TOKENS_NARRATIVE: u32 = 16_384;
const MAX_OUTPUT_TOKENS_NARRATIVE_RETRY: u32 = 32_768;
const MAX_OUTPUT_TOKENS_STRUCTURED_SHOCKS: u32 = 24_576;
const MAX_OUTPUT_TOKENS_HORIZON_PROPOSAL: u32 = 32_768;

/// High-level Gemini scenario service wrapping a [`GeminiTransport`].
#[derive(Clone)]
pub struct GeminiService {
    transport: Arc<dyn GeminiTransport>,
    structured_thinking_level: Option<String>,
    selection_thinking_level: Option<String>,
}

impl GeminiService {
    pub fn new(transport: Arc<dyn GeminiTransport>, config: &Config) -> Self {
        let structured_thinking_level = config
            .structured_thinking_level
            .clone()
            .filter(|s| !s.is_empty());
        let selection_thinking_level = config
            .selection_thinking_level
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| structured_thinking_level.clone());
        Self {
            transport,
            structured_thinking_level,
            selection_thinking_level,
        }
    }

    pub fn transport(&self) -> &Arc<dyn GeminiTransport> {
        &self.transport
    }

    pub async fn verify_ready(&self) -> Result<()> {
        self.transport.verify_ready().await
    }

    pub fn extract_citations(response: &GenerateContentResponse) -> Vec<Citation> {
        extract_citations(response)
    }

    pub async fn select_analogs(
        &self,
        scenario_text: &str,
        event_summaries: &[EventSummary],
        market_context: Option<&Value>,
        language: &str,
    ) -> Result<AnalogSelectionOutput> {
        let eligible_ids: HashSet<&str> = event_summaries.iter().map(|e| e.id.as_str()).collect();
        let system_instruction = if eligible_ids.is_empty() {
            analog_selection_prompt_for_events(None)
        } else {
            analog_selection_prompt_for_events(Some(&eligible_ids))
        };
        let req = GenerateContentRequest {
            system_instruction,
            user_message: format_analog_selection_user_message(
                scenario_text,
                event_summaries,
                market_context,
                language,
            ),
            use_google_search: false,
            response_schema: Some(analog_selection_schema()),
            thinking_level: self.selection_thinking_level.clone(),
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_ANALOG_SELECTION),
        };
        let resp = self.transport.generate_content(&req).await?;
        let text = require_json_text(&resp, "analog selection")?;
        serde_json::from_str(text)
            .map_err(|e| format_json_parse_error(&resp, "analog selection", e))
    }

    pub async fn decompose(
        &self,
        scenario_text: &str,
        language: &str,
    ) -> Result<DecompositionOutput> {
        let req = GenerateContentRequest {
            system_instruction: decomposition_prompt(),
            user_message: format_decomposition_user_message(scenario_text, language),
            use_google_search: false,
            response_schema: Some(decomposition_schema()),
            thinking_level: self.structured_thinking_level.clone(),
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_DECOMPOSITION),
        };
        let resp = self.transport.generate_content(&req).await?;
        let text = require_json_text(&resp, "decomposition")?;
        serde_json::from_str(text).map_err(|e| format_json_parse_error(&resp, "decomposition", e))
    }

    pub async fn propose_shock_edit(
        &self,
        prior_factor_shocks: &[FactorShock],
        adjustment_text: &str,
        envelope: &FactorEnvelope,
        factor_universe_descriptions: &[FactorPromptDescription],
        language: &str,
    ) -> Result<ShockEditPatch> {
        let req = GenerateContentRequest {
            system_instruction: shock_edit_prompt(),
            user_message: format_shock_edit_user_message(
                prior_factor_shocks,
                adjustment_text,
                envelope,
                factor_universe_descriptions,
                language,
            ),
            use_google_search: false,
            response_schema: Some(shock_edit_schema()),
            thinking_level: self.structured_thinking_level.clone(),
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_SHOCK_EDIT),
        };
        let resp = self.transport.generate_content(&req).await?;
        let text = require_json_text(&resp, "shock edit")?;
        serde_json::from_str(text).map_err(|e| format_json_parse_error(&resp, "shock edit", e))
    }

    pub async fn grounded_narrative(
        &self,
        scenario_text: &str,
        envelope: &FactorEnvelope,
        factor_universe_descriptions: &[FactorPromptDescription],
        portfolio: &Portfolio,
        market_context: Option<&Value>,
        language: &str,
    ) -> Result<(String, Vec<Citation>)> {
        let req = GenerateContentRequest {
            system_instruction: grounded_narrative_prompt(),
            user_message: format_grounded_narrative_user_message(
                scenario_text,
                envelope,
                factor_universe_descriptions,
                &portfolio.holdings,
                market_context,
                language,
            ),
            use_google_search: true,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        let resp = self.transport.generate_content(&req).await?;
        if let Some(refusal) = content_refusal(&resp) {
            return Err(refusal);
        }
        let citations = extract_citations(&resp);
        Ok((resp.text.unwrap_or_default(), citations))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn analog_grounded_narrative(
        &self,
        scenario_text: &str,
        as_of_date: NaiveDate,
        selected_analog_events: &[EventSummary],
        envelope: &FactorEnvelope,
        factor_universe_descriptions: &[FactorPromptDescription],
        portfolio: &Portfolio,
        market_context: Option<&Value>,
        language: &str,
    ) -> Result<(String, Vec<Citation>)> {
        let req = GenerateContentRequest {
            system_instruction: analog_grounded_narrative_prompt(),
            user_message: format_analog_grounded_narrative_user_message(
                scenario_text,
                as_of_date,
                selected_analog_events,
                envelope,
                factor_universe_descriptions,
                &portfolio.holdings,
                market_context,
                language,
            ),
            use_google_search: false,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        let narrative = self
            .ungrounded_narrative_with_retry(req, "Analog-only narrative call")
            .await?;
        Ok((narrative, Vec::new()))
    }

    /// Same completeness rule as the live path, without the citation requirement: an empty or
    /// cut-off narrative would leave the shock extraction with no scenario to work from.
    async fn ungrounded_narrative_with_retry(
        &self,
        mut req: GenerateContentRequest,
        context_label: &str,
    ) -> Result<String> {
        const ATTEMPTS: usize = 2;
        for attempt in 1..=ATTEMPTS {
            let resp = self.transport.generate_content(&req).await?;
            if let Some(refusal) = content_refusal(&resp) {
                return Err(refusal);
            }
            let truncated = is_max_tokens_finish(&resp);
            let text = resp.text.unwrap_or_default();
            if !text.trim().is_empty() && !truncated {
                return Ok(text);
            }
            tracing::warn!(
                context = context_label,
                attempt,
                finish_reason = resp.finish_reason.as_deref().unwrap_or(""),
                text_len = text.len(),
                "Narrative attempt incomplete"
            );
            if truncated {
                req.max_output_tokens = Some(MAX_OUTPUT_TOKENS_NARRATIVE_RETRY);
            }
        }
        Err(NamiError::Unavailable(format!(
            "{context_label} returned no complete narrative; please retry."
        )))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn extract_structured_shocks(
        &self,
        narrative: &str,
        envelope: &FactorEnvelope,
        factor_universe_descriptions: &[FactorPromptDescription],
        portfolio: &Portfolio,
        prior_errors: Option<&[String]>,
        per_event_returns: Option<&[AnalogEventReturns]>,
        market_context: Option<&Value>,
        language: &str,
    ) -> Result<ShockProposalOutput> {
        let req = GenerateContentRequest {
            system_instruction: shock_extraction_prompt(),
            user_message: format_shock_extraction_user_message(
                narrative,
                envelope,
                factor_universe_descriptions,
                &portfolio.holdings,
                prior_errors,
                per_event_returns,
                market_context,
                language,
            ),
            use_google_search: false,
            response_schema: Some(shock_proposal_schema()),
            thinking_level: self.structured_thinking_level.clone(),
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_STRUCTURED_SHOCKS),
        };
        let resp = self.transport.generate_content(&req).await?;
        let text = require_json_text(&resp, "shock extraction")?;
        serde_json::from_str(text)
            .map_err(|e| format_json_parse_error(&resp, "shock extraction", e))
    }

    async fn grounded_narrative_with_retry(
        &self,
        mut req: GenerateContentRequest,
        context_label: &str,
    ) -> Result<(String, Vec<Citation>)> {
        const MAX_GROUNDING_RETRIES: usize = 1;
        let base_user_message = req.user_message.clone();
        let mut last_truncated = false;
        let mut last_query_count = 0usize;

        for attempt in 0..=MAX_GROUNDING_RETRIES {
            let resp = self.transport.generate_content(&req).await?;
            if let Some(refusal) = content_refusal(&resp) {
                return Err(refusal);
            }
            let citations = extract_citations(&resp);
            let text = resp.text.clone().unwrap_or_default();
            let truncated = is_max_tokens_finish(&resp);

            if !citations.is_empty() && !text.trim().is_empty() && !truncated {
                return Ok((text, citations));
            }

            last_truncated = truncated;
            last_query_count = resp.web_search_queries.len();

            tracing::warn!(
                context = context_label,
                attempt = attempt + 1,
                finish_reason = resp.finish_reason.as_deref().unwrap_or(""),
                citations = citations.len(),
                web_search_queries = last_query_count,
                text_len = text.len(),
                tokens_out = resp.usage.tokens_out,
                thinking = resp.usage.thinking,
                "Grounded narrative attempt incomplete; evaluating bounded retry"
            );

            if attempt < MAX_GROUNDING_RETRIES {
                let reinforcement = if truncated {
                    "\n\nRETRY NOTICE: Your previous response hit the token limit before completion. \
Keep the narrative strictly to 3-5 concise plain-text sentences while invoking Google Search so \
full grounding citations are returned."
                } else {
                    "\n\nRETRY NOTICE: Your previous response returned no web search grounding \
citations and was rejected. You MUST invoke Google Search for current market data and news \
before writing the 3-5 sentence plain-text narrative."
                };
                req.user_message = format!("{base_user_message}{reinforcement}");
                if truncated {
                    req.max_output_tokens = Some(MAX_OUTPUT_TOKENS_NARRATIVE_RETRY);
                }
            }
        }

        if last_truncated {
            Err(NamiError::Unavailable(format!(
                "{context_label} hit the output token limit before grounding citations completed; please retry."
            )))
        } else if last_query_count > 0 {
            Err(NamiError::Unavailable(format!(
                "{context_label} invoked web search ({last_query_count} queries) but returned no citations; please retry."
            )))
        } else {
            Err(NamiError::Unavailable(format!(
                "{context_label} returned no citations. The model did not invoke web search."
            )))
        }
    }

    /// Two-step shock proposal (Call 2a narrative + Call 2b structured extraction)
    /// with validation-driven retry.
    ///
    /// Generic over `validate_fn` so callers can inject envelope/portfolio validation
    /// without coupling `nami-llm` directly to math validators.
    pub async fn propose_shocks_with_retry<V>(
        &self,
        req: &ProposeShocksRequest<'_>,
        validate_fn: V,
        max_retries: usize,
    ) -> Result<(ShockProposalOutput, Vec<Citation>)>
    where
        V: Fn(&ShockProposalOutput) -> Vec<String>,
    {
        let (narrative, citations) = if req.analog_grounded {
            let (Some(as_of_date), Some(selected_analog_events)) =
                (req.as_of_date, req.selected_analog_events)
            else {
                return Err(NamiError::Validation(
                    "analog_grounded=true requires as_of_date and selected_analog_events"
                        .to_string(),
                ));
            };
            self.analog_grounded_narrative(
                req.scenario_text,
                as_of_date,
                selected_analog_events,
                req.envelope,
                req.factor_universe_descriptions,
                req.portfolio,
                req.market_context,
                req.language,
            )
            .await?
        } else {
            let narrative_req = GenerateContentRequest {
                system_instruction: grounded_narrative_prompt(),
                user_message: format_grounded_narrative_user_message(
                    req.scenario_text,
                    req.envelope,
                    req.factor_universe_descriptions,
                    &req.portfolio.holdings,
                    req.market_context,
                    req.language,
                ),
                use_google_search: true,
                response_schema: None,
                thinking_level: None,
                max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
            };
            self.grounded_narrative_with_retry(narrative_req, "Grounded narrative call")
                .await?
        };

        let mut prior_errors: Vec<String> = Vec::new();
        for attempt in 0..=max_retries {
            let mut shock_output = match self
                .extract_structured_shocks(
                    &narrative,
                    req.envelope,
                    req.factor_universe_descriptions,
                    req.portfolio,
                    if attempt > 0 {
                        Some(prior_errors.as_slice())
                    } else {
                        None
                    },
                    req.per_event_returns,
                    req.market_context,
                    req.language,
                )
                .await
            {
                Ok(parsed) => parsed,
                Err(NamiError::Unavailable(msg))
                    if attempt < max_retries
                        && (msg.contains("Failed to parse Gemini JSON")
                            || msg.contains("empty response")
                            || msg.contains("MAX_TOKENS")) =>
                {
                    prior_errors = vec![format!(
                        "Previous response was not valid JSON matching ShockProposalOutput ({msg}). Return strictly valid JSON with no markdown fences."
                    )];
                    continue;
                }
                Err(err) => return Err(err),
            };
            // Preserve the grounded narrative verbatim regardless of what Call 2b echoed.
            shock_output.narrative = narrative.clone();

            let errors = validate_fn(&shock_output);
            if errors.is_empty() {
                return Ok((shock_output, citations));
            }
            prior_errors = errors;
        }

        Err(NamiError::Unavailable(format!(
            "Shock proposal failed validation after {} attempts: {:?}",
            max_retries + 1,
            prior_errors
        )))
    }

    /// Two-step Macro-First Multi-Horizon shock proposal (Call 1 grounded narrative +
    /// Call 2 structured multi-horizon macro proposal with rolling-H validation retry).
    pub async fn propose_horizon_shocks_with_retry<V>(
        &self,
        req: &ProposeHorizonShocksRequest<'_>,
        validate_fn: V,
        max_retries: usize,
    ) -> Result<(HorizonMacroProposalOutput, Vec<Citation>)>
    where
        V: Fn(&HorizonMacroProposalOutput) -> Vec<String>,
    {
        let narrative_req = GenerateContentRequest {
            system_instruction: if req.is_backdated {
                crate::prompts::horizon_backdated_narrative_prompt()
            } else {
                grounded_narrative_prompt()
            },
            user_message: format_horizon_grounded_narrative_user_message(
                req.scenario_text,
                req.horizons,
                req.factor_universe_descriptions,
                &req.portfolio.holdings,
                req.market_context,
                req.is_backdated,
                Some(req.as_of_date),
                req.language,
            ),
            use_google_search: !req.is_backdated,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        let (narrative, citations) = if req.is_backdated {
            let narrative = self
                .ungrounded_narrative_with_retry(
                    narrative_req,
                    "Backdated multi-horizon narrative call",
                )
                .await?;
            (narrative, Vec::new())
        } else {
            self.grounded_narrative_with_retry(
                narrative_req,
                "Grounded multi-horizon narrative call",
            )
            .await?
        };

        let mut prior_errors: Vec<String> = Vec::new();
        for attempt in 0..=max_retries {
            let struct_req = GenerateContentRequest {
                system_instruction: horizon_macro_proposal_prompt(),
                user_message: format_horizon_macro_user_message(
                    req.scenario_text,
                    &narrative,
                    req.horizons,
                    req.rolling_envelopes,
                    req.factor_universe_descriptions,
                    &req.portfolio.holdings,
                    if attempt > 0 {
                        Some(prior_errors.as_slice())
                    } else {
                        None
                    },
                    req.market_context,
                    req.language,
                ),
                use_google_search: false,
                response_schema: Some(horizon_macro_proposal_schema()),
                thinking_level: self.structured_thinking_level.clone(),
                max_output_tokens: Some(MAX_OUTPUT_TOKENS_HORIZON_PROPOSAL),
            };
            let resp = self.transport.generate_content(&struct_req).await?;
            let text = match require_json_text(&resp, "multi-horizon macro extraction") {
                Ok(t) => t,
                Err(NamiError::Unavailable(msg)) if attempt < max_retries => {
                    prior_errors = vec![format!(
                        "Previous response was empty ({msg}). Return strictly valid JSON matching HorizonMacroProposalOutput."
                    )];
                    continue;
                }
                Err(err) => return Err(err),
            };
            let mut proposal: HorizonMacroProposalOutput = match serde_json::from_str(text) {
                Ok(parsed) => parsed,
                Err(e) if attempt < max_retries => {
                    let trunc = if is_max_tokens_finish(&resp) {
                        " (finishReason=MAX_TOKENS)"
                    } else {
                        ""
                    };
                    prior_errors = vec![format!(
                        "Previous response was malformed JSON{trunc} ({e}). Return strictly valid JSON matching HorizonMacroProposalOutput with no markdown fences."
                    )];
                    continue;
                }
                Err(e) => {
                    return Err(format_json_parse_error(
                        &resp,
                        "multi-horizon macro extraction",
                        e,
                    ));
                }
            };
            proposal.narrative = narrative.clone();

            let errors = validate_fn(&proposal);
            if errors.is_empty() {
                return Ok((proposal, citations));
            }
            prior_errors = errors;
        }

        Err(NamiError::Unavailable(format!(
            "Multi-horizon shock proposal failed validation after {} attempts: {:?}",
            max_retries + 1,
            prior_errors
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use futures_util::stream;
    use indexmap::IndexMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use nami_core::matrix::EnvelopeRow;
    use nami_core::schemas::ShockEditScope;

    struct StaticTokenProvider {
        token: std::result::Result<String, String>,
    }

    #[async_trait]
    impl AccessTokenProvider for StaticTokenProvider {
        async fn access_token(&self) -> Result<String> {
            self.token
                .clone()
                .map_err(|e| NamiError::Unauthorized(e.to_string()))
        }

        async fn verify_ready(&self) -> Result<()> {
            self.access_token().await.map(|_| ())
        }
    }

    struct MockTransport {
        requests: Mutex<Vec<GenerateContentRequest>>,
        responses: Mutex<VecDeque<Result<GenerateContentResponse>>>,
    }

    impl MockTransport {
        fn new(responses: Vec<Result<GenerateContentResponse>>) -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }

        fn captured(&self) -> Vec<GenerateContentRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl GeminiTransport for MockTransport {
        async fn generate_content(
            &self,
            req: &GenerateContentRequest,
        ) -> Result<GenerateContentResponse> {
            self.requests.lock().unwrap().push(req.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(NamiError::Internal("no mock response".to_string())))
        }

        async fn verify_ready(&self) -> Result<()> {
            Ok(())
        }
    }

    fn sample_portfolio() -> Portfolio {
        let mut h = IndexMap::new();
        h.insert("AAPL".to_string(), 0.6);
        h.insert("MSFT".to_string(), 0.4);
        Portfolio::new("Test", "Test", h, Some("QQQ".to_string())).unwrap()
    }

    fn sample_envelope() -> FactorEnvelope {
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".to_string(),
            EnvelopeRow {
                mean: Some(-0.1),
                min: Some(-0.2),
                p10: Some(-0.2),
                p90: Some(0.0),
                max: Some(0.0),
                count: 3,
            },
        );
        env
    }

    #[test]
    fn vertex_urls_match_location_rules() {
        assert_eq!(
            vertex_stream_generate_url("my-proj", "global", "gemini-helium"),
            "https://aiplatform.googleapis.com/v1/projects/my-proj/locations/global/publishers/google/models/gemini-helium:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            vertex_stream_generate_url("my-proj", "us", "gemini-helium"),
            "https://aiplatform.us.rep.googleapis.com/v1/projects/my-proj/locations/us/publishers/google/models/gemini-helium:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            vertex_stream_generate_url("my-proj", "eu", "gemini-helium"),
            "https://aiplatform.eu.rep.googleapis.com/v1/projects/my-proj/locations/eu/publishers/google/models/gemini-helium:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            vertex_stream_generate_url("my-proj", "asia-northeast1", "gemini-helium"),
            "https://asia-northeast1-aiplatform.googleapis.com/v1/projects/my-proj/locations/asia-northeast1/publishers/google/models/gemini-helium:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn call_shape_classification_matches_python() {
        let base = GenerateContentRequest {
            system_instruction: "sys".to_string(),
            user_message: "user".to_string(),
            use_google_search: false,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        assert_eq!(call_shape(&base), "plain");

        let mut structured = base.clone();
        structured.response_schema = Some(json!({"type": "OBJECT"}));
        assert_eq!(call_shape(&structured), "structured");

        let mut grounded = base.clone();
        grounded.use_google_search = true;
        assert_eq!(call_shape(&grounded), "grounded");

        // Tools win when both are set.
        let mut both = structured;
        both.use_google_search = true;
        assert_eq!(call_shape(&both), "grounded");
    }

    #[test]
    fn request_body_omits_deprecated_sampling_params() {
        let req = GenerateContentRequest {
            system_instruction: "sys".to_string(),
            user_message: "hello".to_string(),
            use_google_search: false,
            response_schema: Some(decomposition_schema()),
            thinking_level: Some("MEDIUM".to_string()),
            max_output_tokens: None,
        };
        let body = build_vertex_request_body(&req);
        assert_eq!(body["contents"][0]["parts"][0]["text"], "hello");
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "sys");
        assert!(body.get("tools").is_none());
        let gen = body["generationConfig"].as_object().unwrap();
        assert_eq!(gen["responseMimeType"], "application/json");
        assert!(gen.contains_key("responseSchema"));
        assert_eq!(gen["thinkingConfig"]["thinkingLevel"], "MEDIUM");
        assert!(!gen.contains_key("temperature"));
        assert!(!gen.contains_key("topP"));
        assert!(!gen.contains_key("topK"));

        let grounded_req = GenerateContentRequest {
            system_instruction: "sys".to_string(),
            user_message: "hello".to_string(),
            use_google_search: true,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: None,
        };
        let grounded_body = build_vertex_request_body(&grounded_req);
        assert_eq!(grounded_body["tools"], json!([{ "googleSearch": {} }]));
        assert!(grounded_body.get("generationConfig").is_none());

        let bounded_grounded_req = GenerateContentRequest {
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
            ..grounded_req
        };
        let bounded_body = build_vertex_request_body(&bounded_grounded_req);
        let bounded_gen = bounded_body["generationConfig"].as_object().unwrap();
        assert_eq!(bounded_gen["maxOutputTokens"], MAX_OUTPUT_TOKENS_NARRATIVE);
        assert!(!bounded_gen.contains_key("temperature"));
        assert!(!bounded_gen.contains_key("topP"));
        assert!(!bounded_gen.contains_key("topK"));
    }

    #[tokio::test]
    async fn sse_parser_skips_thought_parts_splits_utf8_and_dedups_grounding() {
        let frame1 = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "internal thought", "thought": true },
                        { "text": "日本語" }
                    ]
                },
                "groundingMetadata": {
                    "groundingChunks": [
                        { "web": { "uri": "https://a.example", "title": "A" } },
                        { "web": { "uri": "", "title": "EmptyUri" } }
                    ]
                }
            }],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 5,
                "thoughtsTokenCount": 30
            }
        });
        let frame2 = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "テスト", "thought": false }
                    ]
                },
                "groundingMetadata": {
                    "groundingChunks": [
                        { "web": { "uri": "https://a.example", "title": "A" } },
                        { "web": { "uri": "https://b.example", "title": "B" } }
                    ]
                }
            }],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 20,
                "thoughtsTokenCount": 50
            }
        });

        let full = format!(": keepalive\r\n\r\ndata: {frame1}\r\n\r\ndata: {frame2}\r\n\r\n");
        let raw = full.into_bytes();
        // Deliberately slice in 7-byte chunks to split multibyte UTF-8 kanji across frames.
        let chunks: Vec<std::result::Result<Bytes, std::io::Error>> = raw
            .chunks(7)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();

        let resp = parse_vertex_sse_stream(stream::iter(chunks), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(resp.text.as_deref(), Some("日本語テスト"));
        assert_eq!(resp.usage.tokens_in, 100);
        assert_eq!(resp.usage.thinking, 50);
        assert_eq!(resp.usage.tokens_out, 70);
        assert_eq!(resp.grounding_chunks.len(), 2);
        assert_eq!(resp.grounding_chunks[0].uri, "https://a.example");
        assert_eq!(resp.grounding_chunks[1].uri, "https://b.example");

        let citations = extract_citations(&resp);
        assert_eq!(citations.len(), 2);
        assert_eq!(citations[0].url, "https://a.example");
        assert_eq!(citations[0].title.as_deref(), Some("A"));
        assert_eq!(citations[0].snippet, None);
        assert!(citations[0].grounding_metadata.is_some());
        assert!(has_grounding(&resp));
    }

    #[tokio::test]
    async fn transport_errors_do_not_expose_the_request_url() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = client
            .get("http://127.0.0.1:1/v1/projects/private-project/locations/global")
            .send()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("private-project"));
        let message = classify_reqwest_error(err, 5).message;
        assert!(!message.contains("private-project"), "{message}");
        assert!(!message.contains("127.0.0.1"), "{message}");
    }

    #[tokio::test]
    async fn sse_parser_enforces_chunk_liveness_timeout() {
        let slow_stream = stream::unfold(0u8, |state| async move {
            if state == 0 {
                let first = Bytes::from_static(
                    b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
                );
                Some((Ok::<Bytes, std::io::Error>(first), 1))
            } else {
                tokio::time::sleep(Duration::from_millis(250)).await;
                None
            }
        });
        let err = parse_vertex_sse_stream(slow_stream, Duration::from_millis(40))
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::GeminiTransient(_)));
        assert!(err.to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn sse_parser_ignores_null_usage_overwrite_and_handles_thought_only_stream() {
        let frame1 = json!({
            "candidates": [{ "content": { "parts": [{ "text": "only thinking", "thought": true }] } }],
            "usageMetadata": { "promptTokenCount": 42, "candidatesTokenCount": 0, "thoughtsTokenCount": 15 }
        });
        let frame2 = json!({
            "candidates": [],
            "usageMetadata": null
        });
        let payload = format!("data: {frame1}\ndata: {frame2}\n");
        let chunks = vec![Ok::<Bytes, std::io::Error>(Bytes::from(payload))];
        let resp = parse_vertex_sse_stream(stream::iter(chunks), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(resp.text, None);
        assert_eq!(resp.usage.tokens_in, 42);
        assert_eq!(resp.usage.thinking, 15);
        assert_eq!(resp.usage.tokens_out, 15);
        assert!(!has_grounding(&resp));
    }

    async fn spawn_mock_vertex_server(
        responses: Vec<(u16, String, Vec<u8>)>,
    ) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&recorded);
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));

        let handle = tokio::spawn(async move {
            loop {
                let next_resp = { queue.lock().unwrap().pop_front() };
                let Some((status, content_type, body)) = next_resp else {
                    break;
                };
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 16_384];
                let n = socket.read(&mut buf).await.unwrap();
                recorded_clone
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());

                let header = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), recorded, handle)
    }

    #[tokio::test]
    async fn vertex_transport_retries_transient_503_and_sends_required_headers() {
        let sse_ok = format!(
            "data: {}\n\n",
            json!({
                "candidates": [{"content": {"parts": [{"text": "{\"ok\":true}"}]}}],
                "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 4, "thoughtsTokenCount": 6}
            })
        );
        let err_503 =
            json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "try again"}})
                .to_string();
        let (base_url, recorded, handle) = spawn_mock_vertex_server(vec![
            (503, "application/json".to_string(), err_503.into_bytes()),
            (200, "text/event-stream".to_string(), sse_ok.into_bytes()),
        ])
        .await;

        let cfg = Config::default();
        let transport = VertexGeminiTransport::new(
            &cfg,
            Arc::new(StaticTokenProvider {
                token: Ok("tok-123".to_string()),
            }),
            reqwest::Client::new(),
        )
        .with_base_url(base_url)
        .with_retry_delays_ms(vec![0, 0]);

        let req = GenerateContentRequest {
            system_instruction: "sys".to_string(),
            user_message: "user".to_string(),
            use_google_search: false,
            response_schema: Some(json!({"type": "OBJECT"})),
            thinking_level: None,
            max_output_tokens: None,
        };
        let resp = transport.generate_content(&req).await.unwrap();
        handle.await.unwrap();

        assert_eq!(resp.text.as_deref(), Some("{\"ok\":true}"));
        assert_eq!(resp.usage.tokens_in, 12);
        assert_eq!(resp.usage.tokens_out, 10);
        assert_eq!(resp.usage.thinking, 6);

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let first_lower = reqs[0].to_lowercase();
        assert!(first_lower.contains("authorization: bearer tok-123"));
        assert!(first_lower.contains("content-type: application/json"));
        assert!(first_lower.contains("x-server-timeout: 120"));
        assert!(reqs[0].contains(":streamGenerateContent?alt=sse"));
    }

    #[tokio::test]
    async fn vertex_transport_never_retries_400_and_maps_504_exhaustion_to_transient() {
        let err_400 =
            json!({"error": {"code": 400, "status": "INVALID_ARGUMENT", "message": "bad schema"}})
                .to_string();
        let (base_url_400, recorded_400, handle_400) = spawn_mock_vertex_server(vec![(
            400,
            "application/json".to_string(),
            err_400.into_bytes(),
        )])
        .await;

        let cfg = Config::default();
        let transport_400 = VertexGeminiTransport::new(
            &cfg,
            Arc::new(StaticTokenProvider {
                token: Ok("tok".to_string()),
            }),
            reqwest::Client::new(),
        )
        .with_base_url(base_url_400)
        .with_retry_delays_ms(vec![0, 0]);

        let req = GenerateContentRequest {
            system_instruction: "s".to_string(),
            user_message: "u".to_string(),
            use_google_search: false,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        let err = transport_400.generate_content(&req).await.unwrap_err();
        handle_400.await.unwrap();
        assert!(matches!(err, NamiError::Internal(_)));
        assert_eq!(recorded_400.lock().unwrap().len(), 1);

        // Exhaust 3 attempts on 504 DEADLINE_EXCEEDED -> GeminiTransient mentioning timeout.
        let err_504 =
            json!({"error": {"code": 504, "status": "DEADLINE_EXCEEDED", "message": "deadline"}})
                .to_string();
        let (base_url_504, recorded_504, handle_504) = spawn_mock_vertex_server(vec![
            (
                504,
                "application/json".to_string(),
                err_504.clone().into_bytes(),
            ),
            (
                504,
                "application/json".to_string(),
                err_504.clone().into_bytes(),
            ),
            (504, "application/json".to_string(), err_504.into_bytes()),
        ])
        .await;

        let transport_504 = VertexGeminiTransport::new(
            &cfg,
            Arc::new(StaticTokenProvider {
                token: Ok("tok".to_string()),
            }),
            reqwest::Client::new(),
        )
        .with_base_url(base_url_504)
        .with_retry_delays_ms(vec![0, 0]);

        let err = transport_504.generate_content(&req).await.unwrap_err();
        handle_504.await.unwrap();
        assert!(matches!(err, NamiError::GeminiTransient(_)));
        assert!(err.to_string().contains("timed out"));
        assert_eq!(recorded_504.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn vertex_transport_verify_ready_checks_config_and_token_provider() {
        let cfg = Config {
            google_cloud_project: "  ".to_string(),
            ..Config::default()
        };
        let bad = VertexGeminiTransport::new(
            &cfg,
            Arc::new(StaticTokenProvider {
                token: Ok("ok".to_string()),
            }),
            reqwest::Client::new(),
        );
        assert!(matches!(
            bad.verify_ready().await.unwrap_err(),
            NamiError::Config(_)
        ));

        let ok_cfg = Config::default();
        let bad_tok = VertexGeminiTransport::new(
            &ok_cfg,
            Arc::new(StaticTokenProvider {
                token: Err("no adc".to_string()),
            }),
            reqwest::Client::new(),
        );
        assert!(matches!(
            bad_tok.verify_ready().await.unwrap_err(),
            NamiError::Unauthorized(_)
        ));

        let good = VertexGeminiTransport::new(
            &ok_cfg,
            Arc::new(StaticTokenProvider {
                token: Ok("ok".to_string()),
            }),
            reqwest::Client::new(),
        );
        good.verify_ready().await.unwrap();
    }

    #[tokio::test]
    async fn gemini_service_all_six_calls_and_thinking_level_fallback() {
        let cfg = Config {
            structured_thinking_level: Some("HIGH".to_string()),
            selection_thinking_level: None, // Must inherit structured_thinking_level.
            ..Config::default()
        };

        let mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some(r#"{"sub_narratives":["a","b"]}"#.to_string()),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"selected_events":[{"event_id":"covid-crash-2020","why_relevant":"r"}],"reasoning":"ok"}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("backdated narrative".to_string()),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("live narrative".to_string()),
                grounding_chunks: vec![GroundingWebChunk {
                    uri: "https://fed.gov/release".to_string(),
                    title: Some("Fed".to_string()),
                    raw: json!({"web": {"uri": "https://fed.gov/release", "title": "Fed"}}),
                }],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"scope":"local","edits":[{"factor":"SPY","new_shock":-0.05,"reasoning":"r"}],"rejection_reason":null}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[{"factor":"SPY","shock":-0.1,"reasoning":"r"}],"periphery_shocks":[],"narrative":"echoed"}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
        ]));

        let service = GeminiService::new(mock.clone(), &cfg);
        let portfolio = sample_portfolio();
        let env = sample_envelope();

        let dec = service.decompose("rates and oil", "en").await.unwrap();
        assert_eq!(dec.sub_narratives, vec!["a", "b"]);

        let sel = service
            .select_analogs("rates", &[], None, "en")
            .await
            .unwrap();
        assert_eq!(sel.selected_events[0].event_id, "covid-crash-2020");

        let (an_text, an_cites) = service
            .analog_grounded_narrative(
                "rates",
                NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
                &[],
                &env,
                &[],
                &portfolio,
                None,
                "en",
            )
            .await
            .unwrap();
        assert_eq!(an_text, "backdated narrative");
        assert!(an_cites.is_empty());

        let (g_text, g_cites) = service
            .grounded_narrative("rates", &env, &[], &portfolio, None, "en")
            .await
            .unwrap();
        assert_eq!(g_text, "live narrative");
        assert_eq!(g_cites.len(), 1);

        let patch = service
            .propose_shock_edit(&[], "halve spy", &env, &[], "en")
            .await
            .unwrap();
        assert_eq!(patch.scope, ShockEditScope::Local);

        let shocks = service
            .extract_structured_shocks(
                "live narrative",
                &env,
                &[],
                &portfolio,
                None,
                None,
                None,
                "en",
            )
            .await
            .unwrap();
        assert_eq!(shocks.factor_shocks.len(), 1);

        let captured = mock.captured();
        assert_eq!(captured.len(), 6);
        // decompose, select_analogs, propose_shock_edit, extract_structured_shocks get HIGH;
        // analog_grounded_narrative and grounded_narrative get None.
        assert_eq!(captured[0].thinking_level.as_deref(), Some("HIGH"));
        assert_eq!(captured[1].thinking_level.as_deref(), Some("HIGH"));
        assert_eq!(captured[2].thinking_level, None);
        assert!(!captured[2].use_google_search);
        assert_eq!(captured[3].thinking_level, None);
        assert!(captured[3].use_google_search);
        assert_eq!(captured[4].thinking_level.as_deref(), Some("HIGH"));
        assert_eq!(captured[5].thinking_level.as_deref(), Some("HIGH"));
    }

    #[tokio::test]
    async fn propose_shocks_with_retry_enforces_citations_overwrites_narrative_and_retries() {
        let cfg = Config::default();
        let portfolio = sample_portfolio();
        let env = sample_envelope();

        // 1) Missing citations on live grounded path fails closed after bounded retry.
        let no_cite_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("ungrounded".to_string()),
                grounding_chunks: Vec::new(),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("still ungrounded".to_string()),
                grounding_chunks: Vec::new(),
                ..Default::default()
            }),
        ]));
        let svc_no_cite = GeminiService::new(no_cite_mock.clone(), &cfg);
        let req = ProposeShocksRequest {
            scenario_text: "oil shock",
            portfolio: &portfolio,
            factor_universe_descriptions: &[],
            envelope: &env,
            analog_grounded: false,
            as_of_date: None,
            selected_analog_events: None,
            per_event_returns: None,
            market_context: None,
            language: "en",
        };
        let err = svc_no_cite
            .propose_shocks_with_retry(&req, |_| Vec::new(), 1)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no citations"));
        assert_eq!(no_cite_mock.captured().len(), 2);
        assert!(no_cite_mock.captured()[1]
            .user_message
            .contains("RETRY NOTICE"));

        // 2) First extraction fails validation, second passes with prior_errors included,
        //    and narrative is overwritten verbatim from Call 2a.
        let retry_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("Authoritative grounded narrative.".to_string()),
                grounding_chunks: vec![GroundingWebChunk {
                    uri: "https://example.org/news".to_string(),
                    title: Some("News".to_string()),
                    raw: json!({"web": {"uri": "https://example.org/news", "title": "News"}}),
                }],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[{"factor":"SPY","shock":-0.5,"reasoning":"too big"}],"periphery_shocks":[],"narrative":"tampered1"}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[{"factor":"SPY","shock":-0.15,"reasoning":"in band"}],"periphery_shocks":[],"narrative":"tampered2"}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
        ]));
        let svc = GeminiService::new(retry_mock.clone(), &cfg);
        let (out, cites) = svc
            .propose_shocks_with_retry(
                &req,
                |proposal| {
                    if proposal.factor_shocks[0].shock < -0.2 {
                        vec!["SPY shock -0.5 outside [-0.2, 0.0]".to_string()]
                    } else {
                        Vec::new()
                    }
                },
                1,
            )
            .await
            .unwrap();

        assert_eq!(out.narrative, "Authoritative grounded narrative.");
        assert_eq!(out.factor_shocks[0].shock, -0.15);
        assert_eq!(cites.len(), 1);
        let captured = retry_mock.captured();
        assert_eq!(captured.len(), 3);
        assert!(!captured[1].user_message.contains("YOUR PREVIOUS PROPOSAL"));
        assert!(captured[2]
            .user_message
            .contains("SPY shock -0.5 outside [-0.2, 0.0]"));

        // 3) analog_grounded=true without as_of_date fails with Validation error.
        let bad_backdated = ProposeShocksRequest {
            analog_grounded: true,
            ..req
        };
        let err = svc
            .propose_shocks_with_retry(&bad_backdated, |_| Vec::new(), 1)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // 4) analog_grounded=true succeeds with empty citations and overwrites narrative.
        let backdated_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("Analog-only backdated narrative.".to_string()),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[{"factor":"SPY","shock":-0.1,"reasoning":"r"}],"periphery_shocks":[],"narrative":"ignored"}"#
                        .to_string(),
                ),
                ..Default::default()
            }),
        ]));
        let svc_backdated = GeminiService::new(backdated_mock, &cfg);
        let events = vec![EventSummary {
            id: "covid-crash-2020".to_string(),
            name: "COVID".to_string(),
            start_date: "2020-02-19".to_string(),
            end_date: "2020-03-23".to_string(),
            tags: vec!["pandemic".to_string()],
            description: "Crash".to_string(),
        }];
        let ok_backdated = ProposeShocksRequest {
            analog_grounded: true,
            as_of_date: NaiveDate::from_ymd_opt(2024, 1, 15),
            selected_analog_events: Some(&events),
            ..req
        };
        let (out_bd, cites_bd) = svc_backdated
            .propose_shocks_with_retry(&ok_backdated, |_| Vec::new(), 1)
            .await
            .unwrap();
        assert_eq!(out_bd.narrative, "Analog-only backdated narrative.");
        assert!(cites_bd.is_empty());

        // 5) Validation failure after exhausting max_retries fails with error.
        let fail_retry_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("Analog narrative".to_string()),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[],"periphery_shocks":[],"narrative":"a"}"#.to_string(),
                ),
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(
                    r#"{"factor_shocks":[],"periphery_shocks":[],"narrative":"b"}"#.to_string(),
                ),
                ..Default::default()
            }),
        ]));
        let svc_fail = GeminiService::new(fail_retry_mock, &cfg);
        let err = svc_fail
            .propose_shocks_with_retry(&ok_backdated, |_| vec!["always invalid".to_string()], 1)
            .await
            .unwrap_err();
        assert!(err
            .to_string()
            .contains("failed validation after 2 attempts"));
    }

    #[tokio::test]
    async fn vertex_transport_retries_inline_sse_deadline_and_mid_stream_drop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(Mutex::new(0usize));
        let attempts_clone = Arc::clone(&attempts);

        let handle = tokio::spawn(async move {
            // Attempt 1: HTTP 200 SSE with inline 504 DEADLINE_EXCEEDED error frame.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await;
                *attempts_clone.lock().unwrap() += 1;
                let body = format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 40}}),
                    json!({"error": {"code": 504, "status": "DEADLINE_EXCEEDED", "message": "timeout"}})
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            // Attempt 2: HTTP 200 SSE truncated mid-frame then abrupt TCP close.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await;
                *attempts_clone.lock().unwrap() += 1;
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n15\r\ndata: {\"candidates\":[\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
                drop(sock);
            }
            // Attempt 3: clean SSE completion.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await;
                *attempts_clone.lock().unwrap() += 1;
                let body = format!(
                    "data: {}\n\n",
                    json!({
                        "candidates": [{"content": {"parts": [{"text": "recovered"}]}}],
                        "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3, "thoughtsTokenCount": 2}
                    })
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let transport = VertexGeminiTransport::new(
            &Config::default(),
            Arc::new(StaticTokenProvider {
                token: Ok("tok".to_string()),
            }),
            reqwest::Client::new(),
        )
        .with_base_url(format!("http://{addr}"))
        .with_retry_delays_ms(vec![0, 0]);

        let req = GenerateContentRequest {
            system_instruction: "s".to_string(),
            user_message: "u".to_string(),
            use_google_search: false,
            response_schema: None,
            thinking_level: None,
            max_output_tokens: Some(MAX_OUTPUT_TOKENS_NARRATIVE),
        };
        let resp = transport.generate_content(&req).await.unwrap();
        handle.await.unwrap();

        assert_eq!(*attempts.lock().unwrap(), 3);
        assert_eq!(resp.text.as_deref(), Some("recovered"));
        // The first attempt reported tokens before it broke off; they are billed too.
        assert_eq!((resp.usage.tokens_in, resp.usage.tokens_out), (107, 45));
    }

    #[tokio::test]
    async fn vertex_transport_never_retries_401_403_404_and_handles_empty_json_response() {
        for status in [401u16, 403, 404] {
            let (base_url, recorded, handle) = spawn_mock_vertex_server(vec![(
                status,
                "application/json".to_string(),
                json!({"error": {"code": status, "message": "denied"}})
                    .to_string()
                    .into_bytes(),
            )])
            .await;

            let transport = VertexGeminiTransport::new(
                &Config::default(),
                Arc::new(StaticTokenProvider {
                    token: Ok("tok".to_string()),
                }),
                reqwest::Client::new(),
            )
            .with_base_url(base_url)
            .with_retry_delays_ms(vec![0, 0]);

            let req = GenerateContentRequest {
                system_instruction: "s".to_string(),
                user_message: "u".to_string(),
                use_google_search: false,
                response_schema: None,
                thinking_level: None,
                max_output_tokens: None,
            };
            let err = transport.generate_content(&req).await.unwrap_err();
            handle.await.unwrap();
            assert!(matches!(err, NamiError::Internal(_)));
            assert_eq!(recorded.lock().unwrap().len(), 1);
        }

        // Empty/whitespace response during structured call fails cleanly.
        let empty_mock = Arc::new(MockTransport::new(vec![Ok(GenerateContentResponse {
            text: Some("   ".to_string()),
            ..Default::default()
        })]));
        let svc = GeminiService::new(empty_mock, &Config::default());
        let err = svc.decompose("rates", "en").await.unwrap_err();
        assert!(err
            .to_string()
            .contains("empty response during decomposition"));

        // extract_citations synthesizes web metadata when raw is Null.
        let resp = GenerateContentResponse {
            text: None,
            usage: UsageTokens::default(),
            grounding_chunks: vec![GroundingWebChunk {
                uri: "https://bis.org/paper".to_string(),
                title: None,
                raw: Value::Null,
            }],
            ..Default::default()
        };
        let cites = extract_citations(&resp);
        assert_eq!(cites.len(), 1);
        assert_eq!(
            cites[0].grounding_metadata.as_ref().unwrap()["web"]["uri"],
            "https://bis.org/paper"
        );
    }

    #[test]
    fn retry_classifier_helpers_cover_all_transient_codes_and_statuses() {
        for code in [408, 429, 500, 502, 503, 504] {
            assert!(is_transient_http_code(code));
        }
        for code in [200, 400, 401, 403, 404, 422] {
            assert!(!is_transient_http_code(code));
        }
        for status in [
            "UNAVAILABLE",
            "DEADLINE_EXCEEDED",
            "INTERNAL",
            "RESOURCE_EXHAUSTED",
        ] {
            assert!(is_transient_grpc_status(status));
        }
        for status in ["INVALID_ARGUMENT", "PERMISSION_DENIED", "NOT_FOUND"] {
            assert!(!is_transient_grpc_status(status));
        }
    }

    #[tokio::test]
    async fn sse_parser_extracts_finish_reason_and_deduplicates_web_search_queries() {
        let frame1 = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "Partial narrative " }] },
                "groundingMetadata": {
                    "webSearchQueries": ["Fed decision Dec 2026", "BoJ JGB yield"]
                }
            }]
        });
        let frame2 = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "truncated" }] },
                "finishReason": "MAX_TOKENS",
                "groundingMetadata": {
                    "webSearchQueries": ["BoJ JGB yield", "VIX term structure"]
                }
            }],
            "usageMetadata": {
                "promptTokenCount": 1237,
                "candidatesTokenCount": 214,
                "thoughtsTokenCount": 5426
            }
        });
        let raw = format!("data: {frame1}\n\ndata: {frame2}\n\n").into_bytes();
        let chunks = vec![Ok::<Bytes, std::io::Error>(Bytes::from(raw))];
        let resp = parse_vertex_sse_stream(stream::iter(chunks), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(resp.finish_reason.as_deref(), Some("MAX_TOKENS"));
        assert_eq!(
            resp.web_search_queries,
            vec![
                "Fed decision Dec 2026",
                "BoJ JGB yield",
                "VIX term structure"
            ]
        );
        assert_eq!(resp.usage.thinking, 5426);
        assert_eq!(resp.usage.tokens_out, 5640);
        assert!(resp.grounding_chunks.is_empty());
    }

    #[test]
    fn a_blocked_prompt_is_a_refusal_not_an_empty_reply() {
        let mut agg = StreamAggregator::default();
        agg.ingest_chunk(&json!({
            "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"},
            "usageMetadata": {"promptTokenCount": 120}
        }))
        .unwrap();
        let resp = agg.finish();
        assert_eq!(resp.usage.tokens_in, 120);
        let err = require_json_text(&resp, "decomposition").unwrap_err();
        assert!(err.to_string().contains("PROHIBITED_CONTENT"), "{err}");
        assert!(content_refusal(&GenerateContentResponse::default()).is_none());
    }

    #[tokio::test]
    async fn grounded_horizon_narrative_retries_max_tokens_and_reports_honest_grounding_errors() {
        // Guard against regressing Gemini Helium token ceilings back to 4k where deep thinking
        // truncates with finishReason=MAX_TOKENS before groundingChunks attach.
        const {
            assert!(MAX_OUTPUT_TOKENS_ANALOG_SELECTION >= 16_384);
            assert!(MAX_OUTPUT_TOKENS_DECOMPOSITION >= 16_384);
            assert!(MAX_OUTPUT_TOKENS_SHOCK_EDIT >= 16_384);
            assert!(MAX_OUTPUT_TOKENS_NARRATIVE >= 16_384);
            assert!(MAX_OUTPUT_TOKENS_NARRATIVE_RETRY >= 32_768);
            assert!(MAX_OUTPUT_TOKENS_STRUCTURED_SHOCKS >= 24_576);
            assert!(MAX_OUTPUT_TOKENS_HORIZON_PROPOSAL >= 32_768);
        }

        let cfg = Config::default();
        let portfolio = sample_portfolio();
        let horizons = vec![("1W".to_string(), 1.0), ("1M".to_string(), 4.0)];
        let rolling = IndexMap::new();
        let req = ProposeHorizonShocksRequest {
            scenario_text: "Auto macro path",
            portfolio: &portfolio,
            horizons: &horizons,
            factor_universe_descriptions: &[],
            rolling_envelopes: &rolling,
            is_backdated: false,
            as_of_date: NaiveDate::from_ymd_opt(2026, 12, 18).unwrap(),
            market_context: None,
            language: "en",
        };
        let valid_horizon_json = json!({
            "narrative": "echoed",
            "macro_assumptions": ["rates up"],
            "checkpoints": [
                {
                    "label": "1W",
                    "horizon_weeks": 1.0,
                    "macro_anchors": [{"factor": "TNX", "shock": 0.0025, "reasoning": "r"}],
                    "overrides": [{"factor": "SPY", "shock": -0.02, "reasoning": "r"}],
                    "periphery_shocks": [],
                    "narrative_note": "1W"
                },
                {
                    "label": "1M",
                    "horizon_weeks": 4.0,
                    "macro_anchors": [{"factor": "TNX", "shock": 0.0050, "reasoning": "r"}],
                    "overrides": [{"factor": "SPY", "shock": -0.05, "reasoning": "r"}],
                    "periphery_shocks": [],
                    "narrative_note": "1M"
                }
            ]
        })
        .to_string();

        // 1) Attempt 0 hits MAX_TOKENS with web search queries and 0 groundingChunks;
        //    retry escalates max_output_tokens to 32_768 and recovers cleanly with citations.
        let recover_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("Truncated intro...".to_string()),
                grounding_chunks: Vec::new(),
                finish_reason: Some("MAX_TOKENS".to_string()),
                web_search_queries: vec!["Fed Dec 2026".to_string(), "BoJ Dec 2026".to_string()],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("Complete grounded multi-horizon narrative.".to_string()),
                grounding_chunks: vec![GroundingWebChunk {
                    uri: "https://federalreserve.gov/release".to_string(),
                    title: Some("Fed".to_string()),
                    raw: json!({"web": {"uri": "https://federalreserve.gov/release", "title": "Fed"}}),
                }],
                finish_reason: Some("STOP".to_string()),
                web_search_queries: vec!["Fed Dec 2026".to_string()],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some(valid_horizon_json),
                finish_reason: Some("STOP".to_string()),
                ..Default::default()
            }),
        ]));
        let svc = GeminiService::new(recover_mock.clone(), &cfg);
        let (proposal, cites) = svc
            .propose_horizon_shocks_with_retry(&req, |_| Vec::new(), 1)
            .await
            .unwrap();
        assert_eq!(
            proposal.narrative,
            "Complete grounded multi-horizon narrative."
        );
        assert_eq!(cites.len(), 1);
        let captured = recover_mock.captured();
        assert_eq!(captured.len(), 3);
        assert_eq!(
            captured[0].max_output_tokens,
            Some(MAX_OUTPUT_TOKENS_NARRATIVE)
        );
        assert_eq!(
            captured[1].max_output_tokens,
            Some(MAX_OUTPUT_TOKENS_NARRATIVE_RETRY)
        );
        assert!(captured[1].user_message.contains("token limit"));
        assert_eq!(
            captured[2].max_output_tokens,
            Some(MAX_OUTPUT_TOKENS_HORIZON_PROPOSAL)
        );

        // 2) Persistent MAX_TOKENS surfaces honest token-limit message (never "did not invoke web search").
        let trunc_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("cut 1".to_string()),
                finish_reason: Some("MAX_TOKENS".to_string()),
                web_search_queries: vec!["q1".to_string()],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("cut 2".to_string()),
                finish_reason: Some("MAX_TOKENS".to_string()),
                web_search_queries: vec!["q2".to_string()],
                ..Default::default()
            }),
        ]));
        let err_trunc = GeminiService::new(trunc_mock, &cfg)
            .propose_horizon_shocks_with_retry(&req, |_| Vec::new(), 1)
            .await
            .unwrap_err();
        assert!(err_trunc.to_string().contains("output token limit"));
        assert!(!err_trunc.to_string().contains("did not invoke web search"));

        // 3) Search invoked (STOP) but Vertex returned 0 grounding chunks surfaces accurate search diagnostic.
        let searched_empty_mock = Arc::new(MockTransport::new(vec![
            Ok(GenerateContentResponse {
                text: Some("n1".to_string()),
                finish_reason: Some("STOP".to_string()),
                web_search_queries: vec!["Fed Dec 2026".to_string(), "BoJ Dec 2026".to_string()],
                ..Default::default()
            }),
            Ok(GenerateContentResponse {
                text: Some("n2".to_string()),
                finish_reason: Some("STOP".to_string()),
                web_search_queries: vec!["Fed Dec 2026".to_string(), "BoJ Dec 2026".to_string()],
                ..Default::default()
            }),
        ]));
        let err_searched = GeminiService::new(searched_empty_mock, &cfg)
            .propose_horizon_shocks_with_retry(&req, |_| Vec::new(), 1)
            .await
            .unwrap_err();
        assert!(err_searched
            .to_string()
            .contains("invoked web search (2 queries)"));
        assert!(err_searched.to_string().contains("no citations"));
    }

    #[tokio::test]
    async fn an_empty_or_cut_off_analog_narrative_never_reaches_shock_extraction() {
        let reply = |text: &str, finish: &str| {
            Ok(GenerateContentResponse {
                text: Some(text.to_string()),
                finish_reason: Some(finish.to_string()),
                ..Default::default()
            })
        };
        let run = |responses| async move {
            let transport = Arc::new(MockTransport::new(responses));
            let service = GeminiService::new(transport.clone(), &Config::default());
            let outcome = service
                .analog_grounded_narrative(
                    "Oil spikes",
                    NaiveDate::from_ymd_opt(2026, 6, 5).unwrap(),
                    &[],
                    &sample_envelope(),
                    &[],
                    &sample_portfolio(),
                    None,
                    "en",
                )
                .await;
            (outcome, transport.captured())
        };

        let (outcome, sent) = run(vec![
            reply("", "MAX_TOKENS"),
            reply("Oil spikes and", "MAX_TOKENS"),
        ])
        .await;
        assert!(matches!(outcome, Err(NamiError::Unavailable(_))));
        assert_eq!(sent.len(), 2);
        assert!(sent[1].max_output_tokens > sent[0].max_output_tokens);

        let (outcome, _) = run(vec![reply(" ", "STOP"), reply("Oil spikes.", "STOP")]).await;
        assert_eq!(outcome.unwrap().0, "Oil spikes.");

        // Filtered text is not a narrative, and the same words are not paid for twice.
        for reason in ["SAFETY", "RECITATION", "PROMPT_BLOCKED_OTHER"] {
            let (outcome, sent) = run(vec![reply("Oil spikes and", reason)]).await;
            let err = outcome.unwrap_err();
            assert!(matches!(err, NamiError::Validation(_)), "{err}");
            assert!(err.to_string().contains(reason), "{err}");
            assert_eq!(sent.len(), 1);
        }
    }
}
